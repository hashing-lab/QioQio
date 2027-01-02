//! 线程安全的 `qioqiod` 权威定时任务存储、崩溃/休眠恢复、租约防重认领与失败退避重试。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use qioqio_contract::{
    ClientLeaseRequest, ClientLeaseResponse, CreateScheduleRequest, MAX_CONCURRENT_SCHEDULE_RUNS,
    MAX_SCHEDULE_RETRIES, MAX_SCHEDULED_TASKS, MISSED_RUN_GRACE_MS, ReportScheduleRunRequest,
    STALE_RUNNING_TIMEOUT_MS, ScheduleRunOrigin, ScheduleRunRecord, ScheduleRunStatus,
    ScheduleSessionMode, ScheduleTrigger, ScheduledTask, SchedulesSnapshot, UpdateScheduleRequest,
    compute_next_run_ms, compute_retry_backoff_ms, validate_schedule_id, validate_webhook_url,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::paths::write_private_atomic;

use super::{
    MAX_LEASE_TTL_MS, MAX_RECENT_RUNS, MIN_LEASE_TTL_MS, SCHEDULES_DOC_VERSION, now_unix_i64,
};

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
        if task.effective_session_mode() == ScheduleSessionMode::ReuseThread
            && let Some(ref tid) = task.thread_id
        {
            if self.thread_ids.iter().any(|t| t == tid) {
                return true;
            }
            // Dedicated `th-sched-*` threads may be materialized lazily by Desktop when it owns
            // the project; archived or CLI-only ReuseThread tasks must fall back to qioqiod.
            return tid.starts_with("th-sched-")
                && !task.project_id.is_empty()
                && self.project_ids.iter().any(|p| p == &task.project_id);
        }
        !task.project_id.is_empty() && self.project_ids.iter().any(|p| p == &task.project_id)
    }
}

#[derive(Debug, Clone)]
struct PendingManualRun {
    schedule_id: String,
    #[allow(dead_code)]
    queued_at_ms: i64,
}

#[derive(Debug, Default, Clone)]
struct ScheduleStoreInner {
    schedules: Vec<ScheduledTask>,
    recent_runs: VecDeque<ScheduleRunRecord>,
    leases: HashMap<String, ClientLease>,
    active_run_heartbeats: HashMap<String, i64>,
    pending_manual_runs: VecDeque<PendingManualRun>,
    harness_bin_override: Option<PathBuf>,
    mock_script_override: Option<PathBuf>,
}

/// 线程安全的 `qioqiod` 权威定时任务存储。
#[derive(Debug)]
pub struct ScheduleStore {
    file_path: Option<PathBuf>,
    load_error: Option<String>,
    inner: Mutex<ScheduleStoreInner>,
    wake_notify: Arc<Notify>,
    run_semaphore: Arc<Semaphore>,
}

impl ScheduleStore {
    /// 从磁盘 `<home>/config/schedules.json` 加载并执行启动期崩溃恢复与防惊群校准。
    #[must_use]
    pub fn load_or_init(file_path: Option<PathBuf>) -> Self {
        let mut inner = ScheduleStoreInner::default();
        let mut load_error = None;
        if let Some(ref path) = file_path {
            match std::fs::read_to_string(path) {
                Ok(raw) => match serde_json::from_str::<PersistedSchedulesDoc>(&raw) {
                    Ok(doc) => {
                        inner.schedules = doc.schedules;
                        inner.recent_runs =
                            doc.recent_runs.into_iter().take(MAX_RECENT_RUNS).collect();
                    }
                    Err(err) => load_error = Some(err.to_string()),
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => load_error = Some(err.to_string()),
            }
        }
        if let Some(ref err) = load_error {
            eprintln!("Cannot read schedule storage; refusing to overwrite it: {err}");
        }
        let store = Self {
            file_path,
            load_error,
            inner: Mutex::new(inner),
            wake_notify: Arc::new(Notify::new()),
            run_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_SCHEDULE_RUNS)),
        };
        store.recover_on_startup(now_unix_i64());
        store
    }

    /// 内存模式构造（供隔离单测与 `ToolRuntime` 默认依赖使用）。
    #[must_use]
    pub fn in_memory() -> Self {
        Self::load_or_init(None)
    }

    /// 供后台循环监听立即唤醒信号（例如外部手动触发）。
    #[must_use]
    pub fn wake_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.wake_notify)
    }

    /// 供后台执行器使用的全局并发许可信号量。
    #[must_use]
    pub fn run_semaphore(&self) -> Arc<Semaphore> {
        Arc::clone(&self.run_semaphore)
    }

    /// 配置无头执行器的 `qioqio-harness` 二进制路径与可选确定性 mock script（供端到端集成测试使用）。
    pub fn set_headless_overrides(
        &self,
        harness_bin: Option<PathBuf>,
        mock_script: Option<PathBuf>,
    ) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.harness_bin_override = harness_bin;
        guard.mock_script_override = mock_script;
    }

    /// 读取无头执行器覆盖配置。
    #[must_use]
    pub fn headless_overrides(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            guard.harness_bin_override.clone(),
            guard.mock_script_override.clone(),
        )
    }

    /// 启动期恢复：
    /// 1. 清理上次进程崩溃/重启遗留的 `Running`/`Queued` 僵死任务，防止永久死锁；
    /// 2. 校准过期超过 5 分钟宽限窗口的启用任务为 `Missed` 并推进至下次未来触发时刻。
    pub fn recover_on_startup(&self, now_ms: i64) -> usize {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
        let mut adjusted = 0usize;
        for task in &mut guard.schedules {
            task.active_run_id = None;
            if matches!(
                task.last_status,
                ScheduleRunStatus::Running | ScheduleRunStatus::Queued
            ) {
                task.last_status = ScheduleRunStatus::Failed;
                task.last_error = Some("Run outcome unknown after daemon restart; schedule paused".to_owned());
                task.updated_at_ms = now_ms;
                task.enabled = false;
                task.next_run_at_ms = None;
                adjusted += 1;
            }
        }
        for rec in &mut guard.recent_runs {
            if rec.finished_at_ms.is_none()
                && matches!(
                    rec.status,
                    ScheduleRunStatus::Running | ScheduleRunStatus::Queued
                )
            {
                rec.status = ScheduleRunStatus::Failed;
                rec.finished_at_ms = Some(now_ms);
                rec.error = Some("Run outcome unknown after daemon restart; schedule paused".to_owned());
                adjusted += 1;
            }
        }
        adjusted += calibrate_missed_runs_locked(&mut guard, now_ms);
        if adjusted > 0
            && let Err(err) = self.persist_or_revert(&mut guard, before)
        {
            eprintln!("{err}");
            return 0;
        }
        adjusted
    }

    /// 校准过期超过宽限窗口（5 分钟）的启用任务：标记 `Missed` 并推进至下一未来触发时刻。
    pub fn calibrate_missed_runs(&self, now_ms: i64) -> usize {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
        let adjusted = calibrate_missed_runs_locked(&mut guard, now_ms);
        if adjusted > 0
            && let Err(err) = self.persist_or_revert(&mut guard, before)
        {
            eprintln!("{err}");
            return 0;
        }
        adjusted
    }

    /// 恢复运行期间因客户端崩溃/掉线长期滞留 `Running` 超时（15 分钟）的僵死任务。
    pub fn recover_stale_running(&self, now_ms: i64) -> usize {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
        let recovered = recover_stale_running_locked(&mut guard, now_ms);
        if recovered > 0
            && let Err(err) = self.persist_or_revert(&mut guard, before)
        {
            eprintln!("{err}");
            return 0;
        }
        recovered
    }

    /// 查询定时任务列表与近期运行历史（可按 `project_id` / `thread_id` 过滤）。
    #[must_use]
    pub fn snapshot(&self, project_id: Option<&str>, thread_id: Option<&str>) -> SchedulesSnapshot {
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
        let matched_ids: HashSet<&str> = schedules.iter().map(|s| s.id.as_str()).collect();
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
    /// 参数校验失败、触发规则非法（含过期单次时间）、Webhook 非法或达到上限时返回错误。
    pub fn create(&self, req: CreateScheduleRequest, now_ms: i64) -> Result<ScheduledTask, String> {
        let title = req.title.trim();
        if title.is_empty() {
            return Err("schedule title cannot be empty".into());
        }
        let prompt = req.prompt.trim();
        if prompt.is_empty() {
            return Err("schedule prompt cannot be empty".into());
        }
        req.trigger.validate_for_schedule(now_ms, req.enabled)?;
        let webhook_url = clean_opt(req.webhook_url);
        if let Some(ref url) = webhook_url {
            validate_webhook_url(url)?;
        }

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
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
        validate_schedule_id(&id)?;
        if guard.schedules.iter().any(|t| t.id == id) {
            return Err(format!("schedule '{id}' already exists"));
        }

        let next_run_at_ms = if req.enabled {
            compute_next_run_ms(&req.trigger, now_ms, req.tz_offset_secs)
        } else {
            None
        };
        let enabled = req.enabled && next_run_at_ms.is_some();

        let mut thread_id = clean_opt(req.thread_id);
        let mut session_dir = clean_opt(req.session_dir);
        let session_mode = req.session_mode.or_else(|| {
            if thread_id.is_some() {
                Some(ScheduleSessionMode::ReuseThread)
            } else {
                Some(ScheduleSessionMode::NewThreadEachRun)
            }
        });
        match session_mode {
            Some(ScheduleSessionMode::NewThreadEachRun) => {
                thread_id = None;
                session_dir = None;
            }
            Some(ScheduleSessionMode::ReuseThread) if thread_id.is_none() => {
                thread_id = Some(format!("th-sched-{}", &Uuid::new_v4().to_string()[..8]));
            }
            Some(ScheduleSessionMode::ReuseThread) | None => {}
        }

        let task = ScheduledTask {
            id,
            project_id: req.project_id.trim().to_owned(),
            project_root: clean_opt(req.project_root),
            thread_id,
            session_dir,
            session_mode,
            title: title.to_owned(),
            prompt: prompt.to_owned(),
            trigger: req.trigger,
            work_mode: req.work_mode,
            enabled,
            tz_offset_secs: req.tz_offset_secs,
            next_run_at_ms,
            last_run_at_ms: None,
            active_run_id: None,
            last_status: ScheduleRunStatus::Idle,
            last_error: None,
            run_count: 0,
            max_runs: req.max_runs.filter(|&m| m > 0),
            model: clean_opt(req.model),
            provider: clean_opt(req.provider),
            profile: clean_opt(req.profile),
            executor: clean_opt(req.executor),
            max_retries: req.max_retries.min(MAX_SCHEDULE_RETRIES),
            retry_count: 0,
            retry_backoff_secs: req.retry_backoff_secs.map(|s| s.clamp(60, 3600)),
            webhook_url,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        guard.schedules.push(task.clone());
        self.persist_or_revert(&mut guard, before)?;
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
        if let Some(Some(ref url)) = req.webhook_url
            && !url.trim().is_empty()
        {
            validate_webhook_url(url)?;
        }

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
        let Some(index) = guard.schedules.iter().position(|t| t.id == id) else {
            return Err(format!("schedule '{id}' not found"));
        };

        let mut candidate = guard.schedules[index].clone();
        let task = &mut candidate;
        let next_enabled = req.enabled.unwrap_or(task.enabled);
        let trigger_or_enable_changed = req.trigger.is_some() || req.enabled == Some(true);
        if trigger_or_enable_changed {
            let effective_trigger = req.trigger.as_ref().unwrap_or(&task.trigger);
            effective_trigger.validate_for_schedule(now_ms, next_enabled)?;
        }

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
            task.retry_count = 0;
            recompute = true;
        }
        if let Some(mode) = req.work_mode {
            task.work_mode = mode;
        }
        if let Some(tz) = req.tz_offset_secs
            && tz != task.tz_offset_secs
        {
            task.tz_offset_secs = tz;
            recompute = true;
        }
        if let Some(max_runs) = req.max_runs {
            task.max_runs = max_runs.filter(|&m| m > 0);
        }
        let explicit_clear_thread = matches!(req.thread_id.as_ref(), Some(None));
        if let Some(thread_id) = req.thread_id {
            task.thread_id = clean_opt(thread_id);
        }
        if let Some(project_root) = req.project_root {
            task.project_root = clean_opt(project_root);
        }
        if let Some(session_dir) = req.session_dir {
            task.session_dir = clean_opt(session_dir);
        }
        if let Some(mode) = req.session_mode {
            task.session_mode = Some(mode);
            match mode {
                ScheduleSessionMode::NewThreadEachRun => {
                    task.thread_id = None;
                    task.session_dir = None;
                }
                ScheduleSessionMode::ReuseThread => {
                    if task.thread_id.is_none() && !explicit_clear_thread {
                        task.thread_id =
                            Some(format!("th-sched-{}", &Uuid::new_v4().to_string()[..8]));
                    }
                }
            }
        }
        if let Some(model) = req.model {
            task.model = clean_opt(model);
        }
        if let Some(provider) = req.provider {
            task.provider = clean_opt(provider);
        }
        if let Some(profile) = req.profile {
            task.profile = clean_opt(profile);
        }
        if let Some(executor) = req.executor {
            task.executor = clean_opt(executor);
        }
        if let Some(max_retries) = req.max_retries {
            task.max_retries = max_retries.min(MAX_SCHEDULE_RETRIES);
        }
        if let Some(retry_backoff_secs) = req.retry_backoff_secs {
            task.retry_backoff_secs = retry_backoff_secs.map(|s| s.clamp(60, 3600));
        }
        if let Some(webhook_url) = req.webhook_url {
            task.webhook_url = clean_opt(webhook_url);
        }
        if let Some(enabled) = req.enabled {
            task.enabled = enabled;
            if enabled {
                task.retry_count = 0;
            }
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
        let updated = candidate.clone();
        guard.schedules[index] = candidate;
        self.persist_or_revert(&mut guard, before)?;
        Ok(updated)
    }

    /// 删除指定定时任务。
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
        let count = guard.schedules.len();
        guard.schedules.retain(|t| t.id != id);
        guard.pending_manual_runs.retain(|p| p.schedule_id != id);
        let removed = guard.schedules.len() != count;
        if removed {
            self.persist_or_revert(&mut guard, before)?;
        }
        Ok(removed)
    }

    /// 手动立即触发指定任务（拒绝并发重入，原子递增计数并记录 Running）。
    ///
    /// # Errors
    /// 任务不存在或当前正在执行中时返回错误。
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
        let before = guard.clone();
        recover_stale_running_locked(&mut guard, now_ms);
        let Some(idx) = guard.schedules.iter().position(|t| t.id == id) else {
            *guard = before;
            return Err(format!("schedule '{id}' not found"));
        };
        if guard.schedules[idx].active_run_id.is_some() {
            *guard = before;
            return Err(format!("schedule '{id}' is already running"));
        }
        guard.pending_manual_runs.retain(|p| p.schedule_id != id);
        let (task, record) = claim_task_locked(&mut guard, idx, now_ms, executor, true);
        self.persist_or_revert(&mut guard, before)?;
        Ok((task, record))
    }

    /// 将手动触发请求排入待认领队列（供外部 API / MCP 在活跃 UI 在线或异步唤醒后台时使用）。
    ///
    /// # Errors
    /// 任务不存在或当前正在执行中时返回错误。
    pub fn enqueue_manual_run(&self, id: &str, now_ms: i64) -> Result<ScheduledTask, String> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
        recover_stale_running_locked(&mut guard, now_ms);
        let Some(task) = guard.schedules.iter_mut().find(|t| t.id == id) else {
            *guard = before;
            return Err(format!("schedule '{id}' not found"));
        };
        if task.active_run_id.is_some() {
            *guard = before;
            return Err(format!("schedule '{id}' is already running"));
        }
        task.last_status = ScheduleRunStatus::Queued;
        task.last_error = None;
        task.updated_at_ms = now_ms;
        let snapshot = task.clone();
        if !guard
            .pending_manual_runs
            .iter()
            .any(|p| p.schedule_id == id)
        {
            guard.pending_manual_runs.push_back(PendingManualRun {
                schedule_id: id.to_owned(),
                queued_at_ms: now_ms,
            });
        }
        self.persist_or_revert(&mut guard, before)?;
        drop(guard);
        self.wake_notify.notify_one();
        Ok(snapshot)
    }

    /// 活跃 UI 客户端心跳与认领：更新租约，先自愈/防惊群校准，再原子认领归属该客户端的手动队列与到期任务。
    pub fn heartbeat_and_claim_for_client(
        &self,
        req: ClientLeaseRequest,
        now_ms: i64,
    ) -> ClientLeaseResponse {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
        // Refresh liveness heartbeats for runs actively tracked by this Desktop client before
        // running stale-timeout recovery so legitimate >15m turns are not killed prematurely.
        if !req.active_run_ids.is_empty() {
            let active_set: HashSet<String> = guard
                .schedules
                .iter()
                .filter_map(|t| t.active_run_id.clone())
                .collect();
            for run_id in &req.active_run_ids {
                if active_set.contains(run_id) {
                    guard.active_run_heartbeats.insert(run_id.clone(), now_ms);
                }
            }
            guard
                .active_run_heartbeats
                .retain(|rid, _| active_set.contains(rid));
        }
        let mut dirty = recover_stale_running_locked(&mut guard, now_ms) > 0;
        dirty |= calibrate_missed_runs_locked(&mut guard, now_ms) > 0;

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

        let mut claimed = Vec::new();
        let mut claimed_ids: HashSet<String> = HashSet::new();

        // 1. 优先认领外部发起的手动触发队列中归属该客户端的任务
        let mut remaining_manual = VecDeque::new();
        while let Some(pending) = guard.pending_manual_runs.pop_front() {
            let target_idx = guard
                .schedules
                .iter()
                .position(|t| t.id == pending.schedule_id);
            if let Some(idx) = target_idx {
                let can_claim = guard.schedules[idx].active_run_id.is_none()
                    && lease.covers(&guard.schedules[idx]);
                if can_claim {
                    let (task, _) = claim_task_locked(&mut guard, idx, now_ms, "desktop", true);
                    claimed_ids.insert(task.id.clone());
                    claimed.push(task);
                    dirty = true;
                } else {
                    remaining_manual.push_back(pending);
                }
            }
        }
        guard.pending_manual_runs = remaining_manual;

        // 2. 认领常规到期任务（已通过防惊群校准，仅包含宽限窗口内到期项）
        let due_indices: Vec<usize> = guard
            .schedules
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                !claimed_ids.contains(&t.id)
                    && t.enabled
                    && t.active_run_id.is_none()
                    && t.next_run_at_ms.is_some_and(|next| next <= now_ms)
                    && lease.covers(t)
            })
            .map(|(idx, _)| idx)
            .collect();

        for idx in due_indices {
            let (task, _) = claim_task_locked(&mut guard, idx, now_ms, "desktop", false);
            claimed.push(task);
            dirty = true;
        }
        if dirty
            && let Err(err) = self.persist_or_revert(&mut guard, before)
        {
            eprintln!("{err}");
            claimed.clear();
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

    /// `qioqiod` 后台循环认领：先自愈/防惊群校准，跳过活跃 UI 租约覆盖的任务，认领其余手动队列与到期任务。
    pub fn claim_due_for_daemon(&self, now_ms: i64) -> Vec<(ScheduledTask, ScheduleRunRecord)> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let before = guard.clone();
        let mut dirty = recover_stale_running_locked(&mut guard, now_ms) > 0;
        dirty |= calibrate_missed_runs_locked(&mut guard, now_ms) > 0;

        guard
            .leases
            .retain(|_, existing| existing.expires_at_ms > now_ms);

        // Never claim more daemon runs than currently available semaphore permits; claiming
        // unbounded tasks beforehand causes queued tasks to hit STALE_RUNNING_TIMEOUT_MS before
        // they even start running.
        let max_claims = self.run_semaphore.available_permits();
        let mut claimed = Vec::new();
        let mut claimed_ids: HashSet<String> = HashSet::new();

        // 1. 优先认领未由活跃 UI 覆盖的手动触发队列项
        let mut remaining_manual = VecDeque::new();
        while let Some(pending) = guard.pending_manual_runs.pop_front() {
            let target_idx = guard
                .schedules
                .iter()
                .position(|t| t.id == pending.schedule_id);
            if let Some(idx) = target_idx {
                let covered_by_ui = guard
                    .leases
                    .values()
                    .any(|lease| lease.covers(&guard.schedules[idx]));
                let can_claim = claimed.len() < max_claims
                    && guard.schedules[idx].active_run_id.is_none()
                    && !covered_by_ui;
                if can_claim {
                    let (task, rec) = claim_task_locked(&mut guard, idx, now_ms, "qioqiod", true);
                    claimed_ids.insert(task.id.clone());
                    claimed.push((task, rec));
                    dirty = true;
                } else {
                    remaining_manual.push_back(pending);
                }
            }
        }
        guard.pending_manual_runs = remaining_manual;

        // 2. 认领常规到期任务（受剩余并发信号量配额约束）
        let remaining_slots = max_claims.saturating_sub(claimed.len());
        let due_indices: Vec<usize> = if remaining_slots == 0 {
            Vec::new()
        } else {
            guard
                .schedules
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    !claimed_ids.contains(&t.id)
                        && t.enabled
                        && t.active_run_id.is_none()
                        && t.next_run_at_ms.is_some_and(|next| next <= now_ms)
                        && !guard.leases.values().any(|lease| lease.covers(t))
                })
                .take(remaining_slots)
                .map(|(idx, _)| idx)
                .collect()
        };

        for idx in due_indices {
            claimed.push(claim_task_locked(&mut guard, idx, now_ms, "qioqiod", false));
            dirty = true;
        }
        if dirty
            && let Err(err) = self.persist_or_revert(&mut guard, before)
        {
            eprintln!("{err}");
            return Vec::new();
        }
        claimed
    }

    /// 记录运行结果（供 Desktop 回调或 `qioqiod` 无头执行完成后调用），支持失败指数退避自动重试。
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
        let before = guard.clone();
        let run_id = req
            .run_id
            .as_deref()
            .ok_or("schedule receipt requires run_id")?;
        let is_manual_run = guard
            .recent_runs
            .iter()
            .find(|r| r.schedule_id == id && r.id == run_id && r.finished_at_ms.is_none())
            .and_then(|r| r.trigger_origin)
            == Some(ScheduleRunOrigin::Manual);
        let Some(task) = guard.schedules.iter_mut().find(|t| t.id == id) else {
            return Err(format!("schedule '{id}' not found"));
        };
        if task.active_run_id.as_deref() != Some(run_id) {
            return Err("schedule receipt does not match active run".to_owned());
        }
        if !matches!(
            req.status,
            ScheduleRunStatus::Running
                | ScheduleRunStatus::Queued
                | ScheduleRunStatus::Succeeded
                | ScheduleRunStatus::Failed
        ) {
            return Err("invalid schedule receipt status".to_owned());
        }
        task.last_status = req.status;
        if matches!(
            req.status,
            ScheduleRunStatus::Succeeded | ScheduleRunStatus::Failed
        ) {
            task.active_run_id = None;
        }
        task.last_error = clean_opt(req.error.clone());
        task.updated_at_ms = now_ms;

        match req.status {
            ScheduleRunStatus::Succeeded => {
                task.retry_count = 0;
            }
            ScheduleRunStatus::Failed => {
                // Only auto-retry if the task was not manually paused / manually run while paused,
                // and do not burn a `max_runs` slot on a failed attempt that is being retried.
                let was_once_timer_deactivated =
                    !is_manual_run && matches!(task.trigger, ScheduleTrigger::Once { .. });
                let hit_max_runs = task
                    .max_runs
                    .is_some_and(|cap| task.run_count >= cap && !was_once_timer_deactivated);
                let eligible_for_retry = task.max_retries > 0
                    && task.retry_count < task.max_retries
                    && (task.enabled || was_once_timer_deactivated)
                    && !(is_manual_run && !task.enabled)
                    && !hit_max_runs;
                if eligible_for_retry {
                    task.retry_count = task.retry_count.saturating_add(1);
                    task.run_count = task.run_count.saturating_sub(1);
                    let backoff_ms =
                        compute_retry_backoff_ms(task.retry_count, task.retry_backoff_secs);
                    let retry_at = now_ms.saturating_add(backoff_ms);
                    task.enabled = true;
                    task.next_run_at_ms = Some(match task.next_run_at_ms {
                        Some(existing) if existing > now_ms => existing.min(retry_at),
                        _ => retry_at,
                    });
                } else {
                    task.retry_count = 0;
                }
            }
            _ => {}
        }

        let updated = task.clone();
        if matches!(
            req.status,
            ScheduleRunStatus::Succeeded | ScheduleRunStatus::Failed
        ) {
            guard.active_run_heartbeats.remove(run_id);
        } else {
            guard.active_run_heartbeats.insert(run_id.to_owned(), now_ms);
        }

        let finished_ms = if matches!(
            req.status,
            ScheduleRunStatus::Running | ScheduleRunStatus::Queued
        ) {
            None
        } else {
            Some(req.finished_at_ms.unwrap_or(now_ms))
        };

        if let Some(rec) = guard
            .recent_runs
            .iter_mut()
            .find(|r| r.schedule_id == id && r.id == run_id && r.finished_at_ms.is_none())
        {
            rec.status = req.status;
            rec.finished_at_ms = finished_ms;
            if let Some(exec) = clean_opt(req.executor) {
                rec.executor = exec;
            }
            if let Some(sum) = clean_opt(req.summary) {
                rec.summary = Some(sum);
            }
            rec.error = clean_opt(req.error);
        } else {
            // If an open run record was evicted from the ring buffer, synthesize the completion
            // record rather than reverting and permanently deadlocking `active_run_id`.
            push_recent_run(
                &mut guard.recent_runs,
                ScheduleRunRecord {
                    id: run_id.to_owned(),
                    schedule_id: id.to_owned(),
                    started_at_ms: updated.last_run_at_ms.unwrap_or(now_ms),
                    finished_at_ms: finished_ms,
                    status: req.status,
                    executor: clean_opt(req.executor).unwrap_or_else(|| "qioqiod".to_owned()),
                    trigger_origin: None,
                    summary: clean_opt(req.summary),
                    error: clean_opt(req.error),
                },
            );
        }

        self.persist_or_revert(&mut guard, before)?;
        Ok(updated)
    }

    /// 检查某任务的指定 `run_id` 是否仍为当前活跃运行（用于信号量等待后防并发重跑）。
    #[must_use]
    pub fn is_run_still_active(&self, schedule_id: &str, run_id: &str) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .schedules
            .iter()
            .any(|t| t.id == schedule_id && t.active_run_id.as_deref() == Some(run_id))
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

    fn persist_or_revert(
        &self,
        inner: &mut ScheduleStoreInner,
        before: ScheduleStoreInner,
    ) -> Result<(), String> {
        if let Err(err) = self.persist_locked(inner) {
            *inner = before;
            return Err(err);
        }
        Ok(())
    }

    fn persist_locked(&self, inner: &ScheduleStoreInner) -> Result<(), String> {
        if let Some(ref err) = self.load_error {
            return Err(format!("schedule storage cannot be read: {err}"));
        }
        let Some(ref path) = self.file_path else {
            return Ok(());
        };
        let doc = PersistedSchedulesDoc {
            version: SCHEDULES_DOC_VERSION,
            schedules: inner.schedules.clone(),
            recent_runs: inner.recent_runs.iter().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&doc)
            .map_err(|err| format!("schedule storage encoding failed: {err}"))?;
        write_private_atomic(path, &bytes)
            .map_err(|err| format!("schedule storage write failed: {err}"))
    }
}

fn recover_stale_running_locked(guard: &mut ScheduleStoreInner, now_ms: i64) -> usize {
    let mut recovered_ids = Vec::new();
    for task in &mut guard.schedules {
        if !matches!(task.last_status, ScheduleRunStatus::Running | ScheduleRunStatus::Queued) || task.active_run_id.is_none() {
            continue;
        }
        let started = task.last_run_at_ms.unwrap_or(task.updated_at_ms);
        let last_alive = task
            .active_run_id
            .as_deref()
            .and_then(|rid| guard.active_run_heartbeats.get(rid).copied())
            .unwrap_or(started)
            .max(started);
        if now_ms.saturating_sub(last_alive) > STALE_RUNNING_TIMEOUT_MS {
            task.last_status = ScheduleRunStatus::Failed;
            task.last_error = Some("Run outcome unknown after timeout; schedule paused".to_owned());
            task.updated_at_ms = now_ms;
            task.enabled = false;
            task.next_run_at_ms = None;
            let cleared = task.active_run_id.take();
            if let Some(ref rid) = cleared {
                guard.active_run_heartbeats.remove(rid);
            }
            recovered_ids.push((task.id.clone(), cleared));
        }
    }
    for (sid, run_id) in &recovered_ids {
        if let Some(rec) = guard.recent_runs.iter_mut().find(|r| {
            r.schedule_id == *sid
                && Some(r.id.as_str()) == run_id.as_deref()
                && r.finished_at_ms.is_none()
        }) {
            rec.status = ScheduleRunStatus::Failed;
            rec.finished_at_ms = Some(now_ms);
            rec.error = Some("Run outcome unknown after timeout; schedule paused".to_owned());
        }
    }
    recovered_ids.len()
}

fn calibrate_missed_runs_locked(guard: &mut ScheduleStoreInner, now_ms: i64) -> usize {
    let mut missed_records = Vec::new();
    let mut adjusted = 0usize;
    for task in &mut guard.schedules {
        if !task.enabled || task.active_run_id.is_some() {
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
                missed_records.push(ScheduleRunRecord {
                    id: format!("run-{}", &Uuid::new_v4().to_string()[..8]),
                    schedule_id: task.id.clone(),
                    started_at_ms: next_ms,
                    finished_at_ms: Some(now_ms),
                    status: ScheduleRunStatus::Missed,
                    executor: "qioqiod".to_owned(),
                    trigger_origin: Some(ScheduleRunOrigin::Timer),
                    summary: Some("Skipped overdue run (>5m grace window)".to_owned()),
                    error: None,
                });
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
    for rec in missed_records {
        push_recent_run(&mut guard.recent_runs, rec);
    }
    adjusted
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

    let run_id = format!("run-{}", Uuid::new_v4());
    task.active_run_id = Some(run_id.clone());
    let claimed = task.clone();
    let record = ScheduleRunRecord {
        id: run_id,
        schedule_id: claimed.id.clone(),
        started_at_ms: now_ms,
        finished_at_ms: None,
        status: ScheduleRunStatus::Running,
        executor: executor.to_owned(),
        trigger_origin: Some(if is_manual { ScheduleRunOrigin::Manual } else { ScheduleRunOrigin::Timer }),
        summary: None,
        error: None,
    };
    push_recent_run(&mut guard.recent_runs, record.clone());
    (claimed, record)
}

fn push_recent_run(queue: &mut VecDeque<ScheduleRunRecord>, record: ScheduleRunRecord) {
    queue.push_front(record);
    while queue.len() > MAX_RECENT_RUNS {
        // Never evict an open (in-flight) run record while finished records remain.
        if let Some(pos) = queue.iter().rposition(|r| r.finished_at_ms.is_some()) {
            queue.remove(pos);
        } else {
            break;
        }
    }
}

pub(crate) fn clean_opt(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}
