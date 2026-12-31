//! 会话摘要面板（Summary Panel）与定时计划（Schedule）领域模型及纯只读投影。
//!
//! 严格遵循三层数据分离原则：不改动 `events.jsonl` 追加历史，仅将实时 Diff、任务、
//! 计划、里程碑、检查点与 `qioqiod` 定时任务投影为轻量的 UI 视图模型。

use serde::{Deserialize, Serialize};

pub use qioqio_contract::{
    ClientLeaseRequest, ClientLeaseResponse, CreateScheduleRequest, CronSpec,
    MIN_SCHEDULE_INTERVAL_SECS, ParsedScheduledPrompt, ReportScheduleRunRequest,
    STALE_RUNNING_TIMEOUT_MS, ScheduleRunRecord, ScheduleRunStatus, ScheduleSessionMode,
    ScheduleTrigger, ScheduleWorkMode, ScheduledTask, SchedulesSnapshot, UpdateScheduleRequest,
    compute_next_run_ms, format_local_datetime_full, format_local_timestamp,
    format_scheduled_trigger_prompt, parse_datetime_or_delay_ms, parse_relative_delay_secs,
    parse_scheduled_trigger_prompt, preview_next_runs, sanitize_schedule_thread_dir_name,
    schedule_auto_compact_target_tokens, schedule_auto_compact_threshold_tokens,
};

use crate::domain::{
    DiffFile, PlanStatus, QueuedMessage, Thread, ThreadId, TimelineItem, ToolStatus, WorkMode,
    WorkspaceStrategy,
};
use crate::i18n::{Locale, tr};

/// 消息区摘要面板的三态显示模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryPanelMode {
    /// 默认展开为右上角结构化摘要卡片。
    #[default]
    Expanded,
    /// 折叠为右上角紧凑单行胶囊。
    Pill,
    /// 完全隐藏（可通过顶栏按钮或 `Cmd/Ctrl+Shift+S` 恢复）。
    Hidden,
}

impl SummaryPanelMode {
    #[must_use]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Expanded => tr(locale, "Expanded Card", "展开摘要面板"),
            Self::Pill => tr(locale, "Compact Pill", "折叠为胶囊"),
            Self::Hidden => tr(locale, "Hidden", "隐藏摘要面板"),
        }
    }
}

fn default_true() -> bool {
    true
}

/// 摘要面板各模块的显隐配置（持久化至 `desktop.toml`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SummarySectionVisibility {
    #[serde(default = "default_true")]
    pub diff: bool,
    #[serde(default = "default_true")]
    pub current_task: bool,
    #[serde(default = "default_true")]
    pub subagents: bool,
    #[serde(default = "default_true")]
    pub background_tasks: bool,
    #[serde(default = "default_true")]
    pub live_views: bool,
    #[serde(default = "default_true")]
    pub artifacts: bool,
    #[serde(default = "default_true")]
    pub schedule: bool,
    #[serde(default = "default_true")]
    pub next_steps: bool,
    #[serde(default = "default_true")]
    pub milestones: bool,
    #[serde(default = "default_true")]
    pub mission_queue: bool,
    #[serde(default = "default_true")]
    pub outline: bool,
}

impl Default for SummarySectionVisibility {
    fn default() -> Self {
        Self {
            diff: true,
            current_task: true,
            subagents: true,
            background_tasks: true,
            live_views: true,
            artifacts: true,
            schedule: true,
            next_steps: true,
            milestones: true,
            mission_queue: true,
            outline: true,
        }
    }
}

/// UI projection row for a single Mission unit received from `qioqio-daemon` / `qioqiod`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionUnitUiRow {
    pub unit_id: String,
    pub title: String,
    pub status: qioqio_daemon::protocol::UnitStatus,
    pub epoch: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_lock: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vantage: Option<String>,
    pub verified_findings: usize,
    pub candidate_findings: usize,
    pub tokens_used: u64,
    pub wall_secs_used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl From<qioqio_daemon::protocol::MissionUnitSummary> for MissionUnitUiRow {
    fn from(u: qioqio_daemon::protocol::MissionUnitSummary) -> Self {
        Self {
            unit_id: u.unit_id,
            title: u.title,
            status: u.status,
            epoch: u.epoch,
            resource_lock: u.resource_lock,
            vantage: u.vantage,
            verified_findings: u.verified_findings,
            candidate_findings: u.candidate_findings,
            tokens_used: u.tokens_used,
            wall_secs_used: u.wall_secs_used,
            session_id: u.session_id,
        }
    }
}

/// UI projection row for a Cloud Web Worker task (`provenance` defaults to `"untrusted"`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudWorkerTaskUiRow {
    pub task_id: String,
    pub kind: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    pub artifact_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueued_mission_id: Option<String>,
}

impl CloudWorkerTaskUiRow {
    /// Cloud Web Worker outputs and artifacts are always treated as untrusted unless explicitly verified locally.
    #[must_use]
    pub fn is_untrusted(&self) -> bool {
        self.provenance
            .as_deref()
            .is_none_or(|p| p.trim().is_empty() || p.eq_ignore_ascii_case("untrusted"))
    }
}

impl From<qioqio_daemon::protocol::CloudWorkerTaskSummary> for CloudWorkerTaskUiRow {
    fn from(t: qioqio_daemon::protocol::CloudWorkerTaskSummary) -> Self {
        Self {
            task_id: t.task_id,
            kind: t.kind,
            status: t.status,
            worker_id: t.worker_id,
            provenance: t.provenance,
            artifact_count: t.artifact_count,
            enqueued_mission_id: t.enqueued_mission_id,
        }
    }
}

/// UI projection of `qioqio_daemon::protocol::MissionSummarySnapshot` (`mission_id: None` allows
/// standalone `cloud_tasks`-only snapshots to render cleanly).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionSnapshotSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<qioqio_daemon::protocol::MissionStatus>,
    pub active_slots: usize,
    pub max_slots: usize,
    pub queued_count: usize,
    pub stalled_count: usize,
    pub completed_count: usize,
    pub total_tokens_used: u64,
    pub mission_token_budget: u64,
    pub wall_secs_used: u64,
    pub mission_wall_budget_secs: u64,
    #[serde(default)]
    pub units: Vec<MissionUnitUiRow>,
    #[serde(default)]
    pub cloud_tasks: Vec<CloudWorkerTaskUiRow>,
    pub updated_at_ms: u64,
}

impl MissionSnapshotSummary {
    #[must_use]
    pub fn has_mission(&self) -> bool {
        self.mission_id.is_some() || !self.units.is_empty()
    }

    #[must_use]
    pub fn is_budget_exhausted(&self) -> bool {
        (self.mission_token_budget > 0 && self.total_tokens_used >= self.mission_token_budget)
            || (self.mission_wall_budget_secs > 0
                && self.wall_secs_used >= self.mission_wall_budget_secs)
    }
}

impl From<qioqio_daemon::protocol::MissionSummarySnapshot> for MissionSnapshotSummary {
    fn from(s: qioqio_daemon::protocol::MissionSummarySnapshot) -> Self {
        Self {
            mission_id: s.mission_id,
            title: s.title,
            status: s.status,
            active_slots: s.active_slots,
            max_slots: s.max_slots,
            queued_count: s.queued_count,
            stalled_count: s.stalled_count,
            completed_count: s.completed_count,
            total_tokens_used: s.total_tokens_used,
            mission_token_budget: s.mission_token_budget,
            wall_secs_used: s.wall_secs_used,
            mission_wall_budget_secs: s.mission_wall_budget_secs,
            units: s.units.into_iter().map(Into::into).collect(),
            cloud_tasks: s.cloud_tasks.into_iter().map(Into::into).collect(),
            updated_at_ms: s.updated_at_ms,
        }
    }
}

/// 会话级任务步骤状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStepStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

impl TaskStepStatus {
    #[must_use]
    pub const fn next_toggle(self) -> Self {
        match self {
            Self::Completed => Self::Pending,
            Self::Pending | Self::InProgress => Self::Completed,
        }
    }
}

/// 任务步骤来源标识，用于在运行时更新 Plan 时保留用户手工添加的条目。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskSource {
    AcpPlan,
    NativePlan,
    ProposedPlan,
    CliTodos,
    #[default]
    User,
}

/// 持久化会话任务/计划条目。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadTaskItem {
    pub id: String,
    pub thread_id: ThreadId,
    pub title: String,
    pub status: TaskStepStatus,
    pub source: TaskSource,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// 里程碑状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneStatus {
    #[default]
    Planned,
    Active,
    Reached,
}

impl MilestoneStatus {
    #[must_use]
    pub const fn cycle_next(self) -> Self {
        match self {
            Self::Planned => Self::Active,
            Self::Active => Self::Reached,
            Self::Reached => Self::Planned,
        }
    }

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Planned => tr(locale, "Planned", "规划中"),
            Self::Active => tr(locale, "Active", "推进中"),
            Self::Reached => tr(locale, "Reached", "已达成"),
        }
    }
}

/// 里程碑来源标识。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneSource {
    Agent,
    Checkpoint,
    #[default]
    User,
}

/// 持久化会话里程碑条目。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadMilestone {
    pub id: String,
    pub thread_id: ThreadId,
    pub title: String,
    pub status: MilestoneStatus,
    pub source: MilestoneSource,
    #[serde(default)]
    pub checkpoint_git_ref: Option<String>,
    #[serde(default)]
    pub reached_at_ms: Option<i64>,
}

/// 投影后的「当前任务」条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryCurrentTask {
    pub title: String,
    pub subtitle: Option<String>,
    pub editable_task_id: Option<String>,
    pub is_live: bool,
}

/// 投影后的「下一步计划 / 待办」条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryNextStep {
    pub id: String,
    pub title: String,
    pub is_queued_message: bool,
    pub editable_task_id: Option<String>,
}

/// 投影后的「已完成待办」条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryCompletedTodo {
    pub id: String,
    pub title: String,
    pub editable_task_id: Option<String>,
}

/// 投影后的「里程碑」条目（融合手工/Agent 里程碑与 Git 检查点）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryMilestoneItem {
    pub id: String,
    pub title: String,
    pub status: MilestoneStatus,
    pub editable_milestone_id: Option<String>,
    pub checkpoint_turn: Option<usize>,
}

/// 消息区摘要面板只读聚合快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSummarySnapshot {
    pub header_label: String,
    pub is_working: bool,
    /// 当前会话生效的 Harness 场景 ID（如 `"minimal"`, `"software-dev"`, `"code-audit"`, `"cyber"`）。
    pub scenario_id: String,
    /// 当前会话绑定的 Git 分支（或 Worktree 分支），非 Git 目录时为 `None`。
    pub branch_name: Option<String>,
    /// 当前会话是否运行在独立隔离的 Git Worktree 中。
    pub is_worktree: bool,
    /// Worktree 路径的简短可读展示形式（如 `~/.qioqio/worktrees/repo/branch`）。
    pub worktree_path: Option<String>,
    pub diff_added: usize,
    pub diff_removed: usize,
    pub diff_files: usize,
    pub current_task: Option<SummaryCurrentTask>,
    pub tasks_done: usize,
    pub tasks_total: usize,
    pub next_steps: Vec<SummaryNextStep>,
    pub completed_todos: Vec<SummaryCompletedTodo>,
    pub milestones: Vec<SummaryMilestoneItem>,
    pub milestones_reached: usize,
    pub milestones_total: usize,
    pub schedules: Vec<ScheduledTask>,
    pub enabled_schedule_count: usize,
    pub next_schedule_ms: Option<i64>,
}

#[must_use]
pub const fn work_mode_to_schedule(mode: WorkMode) -> ScheduleWorkMode {
    match mode {
        WorkMode::Plan => ScheduleWorkMode::Plan,
        WorkMode::Act => ScheduleWorkMode::Act,
        WorkMode::Auto => ScheduleWorkMode::Auto,
        WorkMode::FullAccess => ScheduleWorkMode::FullAccess,
    }
}

#[must_use]
pub const fn schedule_to_work_mode(mode: ScheduleWorkMode) -> WorkMode {
    match mode {
        ScheduleWorkMode::Plan => WorkMode::Plan,
        ScheduleWorkMode::Act => WorkMode::Act,
        ScheduleWorkMode::Auto => WorkMode::Auto,
        ScheduleWorkMode::FullAccess => WorkMode::FullAccess,
    }
}

/// 从真实线程状态、Diff 文件、时间线、任务、里程碑与定时任务中纯函数派生摘要快照。
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn derive_thread_summary(
    thread: &Thread,
    project_name: Option<&str>,
    default_branch: Option<&str>,
    project_default_scenario: Option<&str>,
    diffs: &[DiffFile],
    timeline: &[TimelineItem],
    queued: &[QueuedMessage],
    tasks: &[ThreadTaskItem],
    milestones: &[ThreadMilestone],
    all_schedules: &[ScheduledTask],
    locale: Locale,
) -> ThreadSummarySnapshot {
    let header_label = project_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(thread.title.as_str())
        .to_owned();
    let is_working = thread.status.is_active_work();
    let scenario_id =
        crate::domain::resolve_thread_scenario_id(thread, timeline, project_default_scenario);

    let clean_default_branch = default_branch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (branch_name, is_worktree, worktree_path) = match &thread.workspace_strategy {
        WorkspaceStrategy::Worktree { branch, path } => {
            let clean_br = branch.trim();
            let resolved_br = if !clean_br.is_empty() {
                Some(clean_br.to_owned())
            } else {
                clean_default_branch
            };
            let resolved_path = (!path.trim().is_empty()).then(|| {
                crate::infra::git::shorten_display_path(std::path::Path::new(path))
            });
            (resolved_br, true, resolved_path)
        }
        WorkspaceStrategy::Local => (clean_default_branch, false, None),
    };

    // 1. Diff 行数（优先与实时 diffs 文件表一致，回退 Thread 持久化统计）
    let (diff_added, diff_removed, diff_files) = if !diffs.is_empty() {
        let add = diffs.iter().map(|f| f.added).sum();
        let rem = diffs.iter().map(|f| f.removed).sum();
        (add, rem, diffs.len())
    } else {
        (thread.diff_added, thread.diff_removed, 0)
    };

    // 2. 从最新 ProposedPlanCard 提取结构化计划步骤作为无显式任务时的权威回退
    let latest_plan = timeline.iter().rev().find_map(|item| match item {
        TimelineItem::ProposedPlanCard {
            title,
            steps,
            status,
            ..
        } if !matches!(status, PlanStatus::Rejected) => Some((title, steps, *status)),
        _ => None,
    });

    // 3. 当前任务 + 任务完成计数
    let (tasks_done, tasks_total) = if !tasks.is_empty() {
        let done = tasks
            .iter()
            .filter(|t| t.status == TaskStepStatus::Completed)
            .count();
        (done, tasks.len())
    } else if let Some((_, steps, _)) = latest_plan {
        let done = steps.iter().filter(|s| s.completed).count();
        (done, steps.len())
    } else {
        (0, 0)
    };

    let current_task = tasks
        .iter()
        .find(|t| t.status == TaskStepStatus::InProgress)
        .map(|t| SummaryCurrentTask {
            title: t.title.clone(),
            subtitle: (!t.detail.trim().is_empty()).then(|| t.detail.clone()),
            editable_task_id: Some(t.id.clone()),
            is_live: is_working,
        })
        .or_else(|| {
            // 回退 A：实时运行中的工具调用
            timeline.iter().rev().find_map(|item| {
                let TimelineItem::AssistantTurn { work_log, .. } = item else {
                    return None;
                };
                let running = work_log
                    .iter()
                    .rev()
                    .find(|w| w.status == ToolStatus::Running)?;
                let title = if !running.title.trim().is_empty() {
                    running.title.clone()
                } else {
                    running.kind.label_for(locale).to_owned()
                };
                let subtitle = (!running.target.trim().is_empty()).then(|| running.target.clone());
                Some(SummaryCurrentTask {
                    title,
                    subtitle,
                    editable_task_id: None,
                    is_live: true,
                })
            })
        })
        .or_else(|| {
            // 回退 B：已批准/执行中的 ProposedPlanCard 首条未完成步骤
            latest_plan.and_then(|(plan_title, steps, status)| {
                if matches!(status, PlanStatus::Approved | PlanStatus::Implementing) {
                    steps.iter().find(|s| !s.completed).map(|s| SummaryCurrentTask {
                        title: s.title.clone(),
                        subtitle: Some(plan_title.clone()),
                        editable_task_id: None,
                        is_live: is_working,
                    })
                } else {
                    None
                }
            })
        })
        .or_else(|| {
            // 回退 C：活跃流式/思考状态或待审批态
            if is_working || thread.status.needs_attention() {
                let last_prompt = timeline.iter().rev().find_map(|item| match item {
                    TimelineItem::UserMessage { text, .. } => {
                        let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        (!clean.is_empty()).then(|| clean.chars().take(64).collect::<String>())
                    }
                    _ => None,
                });
                Some(SummaryCurrentTask {
                    title: last_prompt
                        .unwrap_or_else(|| thread.status.label_for(locale).to_owned()),
                    subtitle: Some(thread.status.label_for(locale).to_owned()),
                    editable_task_id: None,
                    is_live: is_working,
                })
            } else {
                None
            }
        });

    // 4. 下一步计划（Pending 任务 -> ProposedPlanCard 后续未完成步骤 -> 排队消息）
    let mut next_steps: Vec<SummaryNextStep> = tasks
        .iter()
        .filter(|t| t.status == TaskStepStatus::Pending)
        .map(|t| SummaryNextStep {
            id: t.id.clone(),
            title: t.title.clone(),
            is_queued_message: false,
            editable_task_id: Some(t.id.clone()),
        })
        .collect();

    if next_steps.is_empty()
        && let Some((_, steps, status)) = latest_plan
    {
        let skip_first = matches!(status, PlanStatus::Approved | PlanStatus::Implementing);
        let pending_iter = steps.iter().filter(|s| !s.completed);
        let iter: Box<dyn Iterator<Item = _>> = if skip_first {
            Box::new(pending_iter.skip(1))
        } else {
            Box::new(pending_iter)
        };
        for step in iter {
            next_steps.push(SummaryNextStep {
                id: format!("plan-step-{}", step.id),
                title: step.title.clone(),
                is_queued_message: false,
                editable_task_id: None,
            });
        }
    }

    for qm in queued {
        let compact: String = qm.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !compact.is_empty() {
            next_steps.push(SummaryNextStep {
                id: format!("queued-{}", qm.id),
                title: compact.chars().take(72).collect(),
                is_queued_message: true,
                editable_task_id: None,
            });
        }
    }

    let completed_todos: Vec<SummaryCompletedTodo> = if !tasks.is_empty() {
        tasks
            .iter()
            .filter(|t| t.status == TaskStepStatus::Completed)
            .map(|t| SummaryCompletedTodo {
                id: t.id.clone(),
                title: t.title.clone(),
                editable_task_id: Some(t.id.clone()),
            })
            .collect()
    } else if let Some((_, steps, _)) = latest_plan {
        steps
            .iter()
            .filter(|s| s.completed)
            .map(|s| SummaryCompletedTodo {
                id: format!("plan-done-{}", s.id),
                title: s.title.clone(),
                editable_task_id: None,
            })
            .collect()
    } else {
        Vec::new()
    };

    // 5. 里程碑（持久化里程碑 + 时间线检查点去重融合；由 Agent 托管状态，未达成项优先前置展示）
    let mut ms_items: Vec<(usize, SummaryMilestoneItem)> = milestones
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            (
                idx,
                SummaryMilestoneItem {
                    id: m.id.clone(),
                    title: m.title.clone(),
                    status: m.status,
                    editable_milestone_id: None,
                    checkpoint_turn: None,
                },
            )
        })
        .collect();
    let known_refs: std::collections::HashSet<&str> = milestones
        .iter()
        .filter_map(|m| m.checkpoint_git_ref.as_deref())
        .collect();
    let mut next_order = ms_items.len();
    for item in timeline {
        if item.is_empty_checkpoint() {
            continue;
        }
        if let TimelineItem::CheckpointMarker {
            id,
            turn_index,
            git_ref,
            files_changed,
            summary,
            ..
        } = item
            && !known_refs.contains(git_ref.as_str())
        {
            let clean_sum = summary.trim();
            let title = if !clean_sum.is_empty()
                && !clean_sum.starts_with("Auto-checkpoint before turn")
            {
                clean_sum.to_owned()
            } else {
                match locale {
                    Locale::EnUs => format!("Checkpoint #{turn_index} ({files_changed} files)"),
                    Locale::ZhCn => format!("检查点 #{turn_index}（{files_changed} 个文件）"),
                }
            };
            ms_items.push((
                next_order,
                SummaryMilestoneItem {
                    id: format!("cp-ms-{id}"),
                    title,
                    status: MilestoneStatus::Reached,
                    editable_milestone_id: None,
                    checkpoint_turn: Some(*turn_index),
                },
            ));
            next_order += 1;
        }
    }
    // Unreached milestones surface first (`Active` -> `Planned`), followed by `Reached`
    // (most recently reached first) so compact previews never hide upcoming milestones behind
    // older completed ones.
    ms_items.sort_by_key(|(idx, m)| match m.status {
        MilestoneStatus::Active => (0u8, *idx),
        MilestoneStatus::Planned => (1u8, *idx),
        MilestoneStatus::Reached => (2u8, usize::MAX - *idx),
    });
    let ms_items: Vec<SummaryMilestoneItem> = ms_items.into_iter().map(|(_, m)| m).collect();
    let milestones_reached = ms_items
        .iter()
        .filter(|m| m.status == MilestoneStatus::Reached)
        .count();
    let milestones_total = ms_items.len();

    // 6. Schedule（匹配当前对话或当前项目，启用优先、最近触发优先）
    let mut schedules: Vec<ScheduledTask> = all_schedules
        .iter()
        .filter(|s| {
            s.thread_id.as_deref() == Some(thread.id.as_str())
                || (s.thread_id.is_none()
                    && !thread.project_id.is_empty()
                    && s.project_id == thread.project_id)
                || (s.thread_id.is_none() && s.project_id.is_empty())
        })
        .cloned()
        .collect();
    schedules.sort_by_key(|s| {
        (
            !s.enabled,
            s.next_run_at_ms.unwrap_or(i64::MAX),
            std::cmp::Reverse(s.created_at_ms),
        )
    });
    let enabled_schedule_count = schedules.iter().filter(|s| s.enabled).count();
    let next_schedule_ms = schedules
        .iter()
        .filter(|s| s.enabled)
        .filter_map(|s| s.next_run_at_ms)
        .min();

    ThreadSummarySnapshot {
        header_label,
        is_working,
        scenario_id,
        branch_name,
        is_worktree,
        worktree_path,
        diff_added,
        diff_removed,
        diff_files,
        current_task,
        tasks_done,
        tasks_total,
        next_steps,
        completed_todos,
        milestones: ms_items,
        milestones_reached,
        milestones_total,
        schedules,
        enabled_schedule_count,
        next_schedule_ms,
    }
}

/// 将 `ScheduleTrigger` 格式化为简洁可读的中英文触发摘要。
#[must_use]
pub fn format_schedule_trigger_label(
    trigger: &ScheduleTrigger,
    now_ms: i64,
    tz_offset_secs: i32,
    locale: Locale,
) -> String {
    match trigger {
        ScheduleTrigger::Once { run_at_ms } => {
            let ts = format_local_timestamp(*run_at_ms, now_ms, tz_offset_secs);
            match locale {
                Locale::EnUs => format!("Once · {ts}"),
                Locale::ZhCn => format!("单次 · {ts}"),
            }
        }
        ScheduleTrigger::Interval { every_secs } => {
            if every_secs % 86_400 == 0 {
                let d = every_secs / 86_400;
                match locale {
                    Locale::EnUs => format!("Every {d}d"),
                    Locale::ZhCn => format!("每 {d} 天"),
                }
            } else if every_secs % 3600 == 0 {
                let h = every_secs / 3600;
                match locale {
                    Locale::EnUs => format!("Every {h}h"),
                    Locale::ZhCn => format!("每 {h} 小时"),
                }
            } else if every_secs % 60 == 0 {
                let m = every_secs / 60;
                match locale {
                    Locale::EnUs => format!("Every {m}m"),
                    Locale::ZhCn => format!("每 {m} 分钟"),
                }
            } else {
                match locale {
                    Locale::EnUs => format!("Every {every_secs}s"),
                    Locale::ZhCn => format!("每 {every_secs} 秒"),
                }
            }
        }
        ScheduleTrigger::Cron { expr } => {
            let e = expr.trim();
            match (e, locale) {
                ("0 9 * * *", Locale::ZhCn) => "每天 09:00".into(),
                ("0 9 * * *", Locale::EnUs) => "Daily 09:00".into(),
                ("30 9 * * 1-5", Locale::ZhCn) => "工作日 09:30".into(),
                ("30 9 * * 1-5", Locale::EnUs) => "Weekdays 09:30".into(),
                ("0 9 * * 1-5", Locale::ZhCn) => "工作日 09:00".into(),
                ("0 9 * * 1-5", Locale::EnUs) => "Weekdays 09:00".into(),
                ("0 * * * *", Locale::ZhCn) => "每小时整点".into(),
                ("0 * * * *", Locale::EnUs) => "Hourly".into(),
                _ => format!("Cron {e}"),
            }
        }
    }
}

/// 格式化距下一次触发的紧凑倒计时文案（如 `12m 后` / `in 12m` / `即将触发`）。
#[must_use]
pub fn format_countdown_label(now_ms: i64, next_ms: i64, locale: Locale) -> String {
    let diff_secs = (next_ms - now_ms) / 1000;
    if diff_secs <= 30 {
        return tr(locale, "due soon", "即将触发").to_owned();
    }
    if diff_secs < 3600 {
        let mins = (diff_secs + 59) / 60;
        return match locale {
            Locale::EnUs => format!("in {mins}m"),
            Locale::ZhCn => format!("{mins}m 后"),
        };
    }
    if diff_secs < 86_400 {
        let hrs = diff_secs / 3600;
        let rem_m = (diff_secs % 3600) / 60;
        return match locale {
            Locale::EnUs => {
                if rem_m > 0 {
                    format!("in {hrs}h{rem_m}m")
                } else {
                    format!("in {hrs}h")
                }
            }
            Locale::ZhCn => {
                if rem_m > 0 {
                    format!("{hrs}h{rem_m}m 后")
                } else {
                    format!("{hrs}h 后")
                }
            }
        };
    }
    let days = diff_secs / 86_400;
    match locale {
        Locale::EnUs => format!("in {days}d"),
        Locale::ZhCn => format!("{days}天后"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::SessionStatus;
    use crate::domain::{PlanStep, ReasoningEffort, WorkspaceStrategy};

    fn sample_thread() -> Thread {
        Thread {
            id: "thr-1".into(),
            project_id: "proj-1".into(),
            title: "Build summary panel".into(),
            pinned: false,
            status: SessionStatus::RunningTools,
            work_mode: WorkMode::Act,
            workspace_strategy: WorkspaceStrategy::Local,
            model_id: "claude-sonnet-4-5".into(),
            agent_backend: crate::infra::service::AgentBackend::Native,
            reasoning_effort: ReasoningEffort::High,
            context_used_tokens: 0,
            context_limit_tokens: 200_000,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 12,
            diff_removed: 3,
            updated_at: "13:00".into(),
            created_at_ms: 0,
            last_activity_ms: 0,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: None,
            room_config: None,
            synced_event_head_id: None,
            resume_pending: false,
            title_source: crate::domain::ThreadTitleSource::AutoGenerated,
        }
    }

    #[test]
    fn derives_summary_from_tasks_plan_checkpoints_and_schedules() {
        let thread = sample_thread();
        let timeline = vec![
            TimelineItem::ProposedPlanCard {
                id: "plan-1".into(),
                title: "Rollout".into(),
                markdown: String::new(),
                steps: vec![
                    PlanStep {
                        id: "s1".into(),
                        title: "Step 1".into(),
                        completed: true,
                    },
                    PlanStep {
                        id: "s2".into(),
                        title: "Step 2".into(),
                        completed: false,
                    },
                ],
                status: PlanStatus::Implementing,
            },
            TimelineItem::CheckpointMarker {
                id: "cp-empty".into(),
                turn_index: 0,
                git_ref: "refs/qioqio/checkpoints/0".into(),
                files_changed: 0,
                added: 0,
                removed: 0,
                summary: String::new(),
            },
            TimelineItem::CheckpointMarker {
                id: "cp-1".into(),
                turn_index: 1,
                git_ref: "refs/qioqio/checkpoints/1".into(),
                files_changed: 2,
                added: 12,
                removed: 3,
                summary: "Phase 1 complete".into(),
            },
        ];
        let tasks = vec![
            ThreadTaskItem {
                id: "t1".into(),
                thread_id: "thr-1".into(),
                title: "Build qioqiod schedule store".into(),
                status: TaskStepStatus::Completed,
                source: TaskSource::NativePlan,
                detail: String::new(),
                updated_at_ms: 1,
            },
            ThreadTaskItem {
                id: "t2".into(),
                thread_id: "thr-1".into(),
                title: "Render floating summary panel".into(),
                status: TaskStepStatus::InProgress,
                source: TaskSource::NativePlan,
                detail: "summary_panel/mod.rs".into(),
                updated_at_ms: 2,
            },
            ThreadTaskItem {
                id: "t3".into(),
                thread_id: "thr-1".into(),
                title: "Capture 4-theme screenshots".into(),
                status: TaskStepStatus::Pending,
                source: TaskSource::NativePlan,
                detail: String::new(),
                updated_at_ms: 3,
            },
        ];
        let milestones = vec![ThreadMilestone {
            id: "ms-1".into(),
            thread_id: "thr-1".into(),
            title: "Ship v0.9 summary".into(),
            status: MilestoneStatus::Active,
            source: MilestoneSource::User,
            checkpoint_git_ref: None,
            reached_at_ms: None,
        }];
        let schedules = vec![ScheduledTask {
            id: "sched-1".into(),
            project_id: "proj-1".into(),
            project_root: None,
            thread_id: Some("thr-1".into()),
            session_dir: None,
            session_mode: None,
            title: "Nightly check".into(),
            prompt: "Run cargo test".into(),
            trigger: ScheduleTrigger::Cron {
                expr: "0 9 * * *".into(),
            },
            work_mode: ScheduleWorkMode::Plan,
            enabled: true,
            tz_offset_secs: 28800,
            next_run_at_ms: Some(1_800_000_600_000),
            last_run_at_ms: None,
            active_run_id: None,
            last_status: ScheduleRunStatus::Idle,
            last_error: None,
            run_count: 0,
            max_runs: None,
            model: None,
            provider: None,
            profile: None,
            executor: None,
            max_retries: 0,
            retry_count: 0,
            retry_backoff_secs: None,
            webhook_url: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        }];

        let snap = derive_thread_summary(
            &thread,
            Some("qioqio-harness"),
            Some("main"),
            None,
            &[],
            &timeline,
            &[],
            &tasks,
            &milestones,
            &schedules,
            Locale::ZhCn,
        );
        assert_eq!(snap.header_label, "qioqio-harness");
        assert_eq!(snap.scenario_id, "minimal");
        assert_eq!(snap.branch_name.as_deref(), Some("main"));
        assert!(!snap.is_worktree);
        assert!(snap.worktree_path.is_none());
        assert_eq!((snap.diff_added, snap.diff_removed), (12, 3));
        assert_eq!(
            snap.current_task.as_ref().map(|c| c.title.as_str()),
            Some("Render floating summary panel")
        );
        assert_eq!((snap.tasks_done, snap.tasks_total), (1, 3));
        assert_eq!(snap.next_steps.len(), 1);
        assert_eq!(snap.next_steps[0].title, "Capture 4-theme screenshots");
        assert_eq!((snap.milestones_reached, snap.milestones_total), (1, 2));
        assert_eq!(snap.enabled_schedule_count, 1);

        let mut wt_thread = thread;
        wt_thread.workspace_strategy = WorkspaceStrategy::Worktree {
            branch: "feat/summary-wt".into(),
            path: "/tmp/qioqio-worktrees/qioqio-harness/feat-summary-wt".into(),
        };
        let wt_snap = derive_thread_summary(
            &wt_thread,
            Some("qioqio-harness"),
            Some("main"),
            Some("software-dev"),
            &[],
            &timeline,
            &[],
            &tasks,
            &milestones,
            &schedules,
            Locale::EnUs,
        );
        assert_eq!(wt_snap.scenario_id, "software-dev");
        assert_eq!(wt_snap.branch_name.as_deref(), Some("feat/summary-wt"));
        assert!(wt_snap.is_worktree);
        assert_eq!(
            wt_snap.worktree_path.as_deref(),
            Some("/tmp/qioqio-worktrees/qioqio-harness/feat-summary-wt")
        );
    }

    #[test]
    fn milestones_prioritize_unreached_ahead_of_reached_and_stay_agent_managed() {
        let mut thread = sample_thread();
        thread.id = "thr-ms".into();
        let milestones = vec![
            ThreadMilestone {
                id: "m1".into(),
                thread_id: "thr-ms".into(),
                title: "Step 1 done".into(),
                status: MilestoneStatus::Reached,
                source: MilestoneSource::Agent,
                checkpoint_git_ref: None,
                reached_at_ms: Some(1),
            },
            ThreadMilestone {
                id: "m2".into(),
                thread_id: "thr-ms".into(),
                title: "Step 2 done".into(),
                status: MilestoneStatus::Reached,
                source: MilestoneSource::Agent,
                checkpoint_git_ref: None,
                reached_at_ms: Some(2),
            },
            ThreadMilestone {
                id: "m3".into(),
                thread_id: "thr-ms".into(),
                title: "Step 3 upcoming".into(),
                status: MilestoneStatus::Planned,
                source: MilestoneSource::Agent,
                checkpoint_git_ref: None,
                reached_at_ms: None,
            },
            ThreadMilestone {
                id: "m4".into(),
                thread_id: "thr-ms".into(),
                title: "Step 4 in progress".into(),
                status: MilestoneStatus::Active,
                source: MilestoneSource::Agent,
                checkpoint_git_ref: None,
                reached_at_ms: None,
            },
        ];
        let snap = derive_thread_summary(
            &thread,
            Some("proj"),
            None,
            Some("code-audit"),
            &[],
            &[],
            &[],
            &[],
            &milestones,
            &[],
            Locale::ZhCn,
        );
        let ordered_ids: Vec<&str> = snap.milestones.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ordered_ids, vec!["m4", "m3", "m2", "m1"]);
        assert!(snap.milestones.iter().all(|m| m.editable_milestone_id.is_none()));
    }
}
