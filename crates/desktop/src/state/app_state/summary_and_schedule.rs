//! 会话摘要面板（三态/动画状态、任务、里程碑）与全链路 Schedule（`qioqiod` 双向同步 + 离线回退）状态控制。

use chrono::Local;

use super::*;
use crate::i18n::tr;

/// 摘要面板内局部折叠与快捷新增输入状态（纯 UI 瞬态）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummaryQuickAddTarget {
    Task,
    Milestone,
    LiveView,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SummaryPanelExpandState {
    pub mission_queue_collapsed: bool,
    pub live_views_collapsed: bool,
    pub schedules_collapsed: bool,
    pub next_steps_collapsed: bool,
    pub milestones_collapsed: bool,
    pub outline_collapsed: bool,
    pub mission_queue_expanded: bool,
    pub live_views_expanded: bool,
    pub schedules_expanded: bool,
    /// Schedule item currently expanded inline inside the Summary Panel (click-to-preview).
    pub expanded_schedule_id: Option<String>,
    pub next_steps_expanded: bool,
    pub milestones_expanded: bool,
    /// Active unit id currently targeted by the inline Mission Steer box.
    pub mission_steer_unit_id: Option<String>,
    /// 是否展开「待办清单」下的已完成条目分组。
    pub completed_todos_expanded: bool,
    pub quick_add_target: Option<SummaryQuickAddTarget>,
    /// 当窄屏或右侧栏打开导致自动折叠为胶囊时，允许用户点击胶囊临时浮层展开查看。
    pub narrow_overlay_expanded: bool,
}

impl SummaryPanelExpandState {
    /// 折叠或展开整个分区（收起为单行标题或展开内容）。
    pub fn toggle_section_collapsed(&mut self, section: SummarySectionKind) {
        match section {
            SummarySectionKind::MissionQueue => {
                self.mission_queue_collapsed = !self.mission_queue_collapsed;
                if self.mission_queue_collapsed {
                    self.mission_queue_expanded = false;
                    self.mission_steer_unit_id = None;
                }
            }
            SummarySectionKind::LiveViews => {
                self.live_views_collapsed = !self.live_views_collapsed;
                if self.live_views_collapsed {
                    self.live_views_expanded = false;
                    if self.quick_add_target == Some(SummaryQuickAddTarget::LiveView) {
                        self.quick_add_target = None;
                    }
                }
            }
            SummarySectionKind::Schedule => {
                self.schedules_collapsed = !self.schedules_collapsed;
                if self.schedules_collapsed {
                    self.schedules_expanded = false;
                    self.expanded_schedule_id = None;
                }
            }
            SummarySectionKind::NextSteps => {
                self.next_steps_collapsed = !self.next_steps_collapsed;
                if self.next_steps_collapsed {
                    self.next_steps_expanded = false;
                    self.completed_todos_expanded = false;
                    if self.quick_add_target == Some(SummaryQuickAddTarget::Task) {
                        self.quick_add_target = None;
                    }
                }
            }
            SummarySectionKind::Milestones => {
                self.milestones_collapsed = !self.milestones_collapsed;
                if self.milestones_collapsed {
                    self.milestones_expanded = false;
                    if self.quick_add_target == Some(SummaryQuickAddTarget::Milestone) {
                        self.quick_add_target = None;
                    }
                }
            }
            SummarySectionKind::Outline => {
                self.outline_collapsed = !self.outline_collapsed;
            }
            SummarySectionKind::Diff
            | SummarySectionKind::CurrentTask
            | SummarySectionKind::Subagents
            | SummarySectionKind::BackgroundTasks
            | SummarySectionKind::Artifacts => {}
        }
    }

    /// 展开或收起某分区的超出条目（采用单分区手风琴策略：展开一个分区时自动收起其他分区的超长列表，保证面板永不溢出无需滚动）。
    pub fn toggle_section_expanded(&mut self, section: SummarySectionKind) {
        match section {
            SummarySectionKind::MissionQueue => {
                let next = !self.mission_queue_expanded;
                self.mission_queue_expanded = next;
                if next {
                    self.mission_queue_collapsed = false;
                    self.live_views_expanded = false;
                    self.schedules_expanded = false;
                    self.next_steps_expanded = false;
                    self.milestones_expanded = false;
                }
            }
            SummarySectionKind::LiveViews => {
                let next = !self.live_views_expanded;
                self.live_views_expanded = next;
                if next {
                    self.live_views_collapsed = false;
                    self.mission_queue_expanded = false;
                    self.schedules_expanded = false;
                    self.next_steps_expanded = false;
                    self.milestones_expanded = false;
                }
            }
            SummarySectionKind::Schedule => {
                let next = !self.schedules_expanded;
                self.schedules_expanded = next;
                if next {
                    self.schedules_collapsed = false;
                    self.mission_queue_expanded = false;
                    self.live_views_expanded = false;
                    self.next_steps_expanded = false;
                    self.milestones_expanded = false;
                }
            }
            SummarySectionKind::NextSteps => {
                let next = !self.next_steps_expanded;
                self.next_steps_expanded = next;
                if next {
                    self.next_steps_collapsed = false;
                    self.mission_queue_expanded = false;
                    self.live_views_expanded = false;
                    self.schedules_expanded = false;
                    self.milestones_expanded = false;
                }
            }
            SummarySectionKind::Milestones => {
                let next = !self.milestones_expanded;
                self.milestones_expanded = next;
                if next {
                    self.milestones_collapsed = false;
                    self.mission_queue_expanded = false;
                    self.live_views_expanded = false;
                    self.schedules_expanded = false;
                    self.next_steps_expanded = false;
                }
            }
            SummarySectionKind::Diff
            | SummarySectionKind::CurrentTask
            | SummarySectionKind::Subagents
            | SummarySectionKind::BackgroundTasks
            | SummarySectionKind::Artifacts
            | SummarySectionKind::Outline => {}
        }
    }
}

/// 摘要面板可开关的模块标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummarySectionKind {
    Diff,
    CurrentTask,
    MissionQueue,
    Subagents,
    BackgroundTasks,
    LiveViews,
    Artifacts,
    Schedule,
    NextSteps,
    Milestones,
    Outline,
}

/// Schedule 弹窗的触发模式选择器。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScheduleTriggerKind {
    #[default]
    Once,
    Interval,
    Cron,
}

impl ScheduleTriggerKind {
    pub const ALL: [Self; 3] = [Self::Once, Self::Interval, Self::Cron];

    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::Once => tr(locale, "Once", "一次性"),
            Self::Interval => tr(locale, "Interval", "定时间隔"),
            Self::Cron => tr(locale, "Cron", "Cron 表达式"),
        }
    }
}

/// Schedule 会话策略（3 选 1：专属持久会话 / 绑定已有会话 / 每次新建会话）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScheduleScope {
    #[default]
    DedicatedThread,
    ExistingThread,
    NewThreadEachRun,
}

impl ScheduleScope {
    #[must_use]
    pub const fn label_for(self, locale: Locale) -> &'static str {
        match self {
            Self::DedicatedThread => tr(locale, "Dedicated thread", "新建专属持久对话"),
            Self::ExistingThread => tr(locale, "Existing thread", "绑定已有对话"),
            Self::NewThreadEachRun => tr(locale, "New thread each run", "每次新建对话"),
        }
    }
}

/// Schedule 创建/编辑弹窗的草稿状态（与 `InputState`/`TextareaState` 协同）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleDraftState {
    pub editing_id: Option<String>,
    pub trigger_kind: ScheduleTriggerKind,
    pub scope: ScheduleScope,
    /// `ExistingThread` 模式下选中的目标单人会话 ID（编辑时锁定原计划绑定的会话，防止静默换绑）。
    pub target_thread_id: Option<String>,
    pub work_mode: WorkMode,
    pub enabled: bool,
    pub error: Option<String>,
    pub seed_nl: Option<String>,
    pub nl_in_flight: bool,
    pub nl_error: Option<String>,
    pub nl_generation: u64,
    pub seed_title: Option<String>,
    pub seed_trigger: Option<String>,
    pub seed_prompt: Option<String>,
    pub seed_max_runs: Option<String>,
}

impl Default for ScheduleDraftState {
    fn default() -> Self {
        Self {
            editing_id: None,
            trigger_kind: ScheduleTriggerKind::Interval,
            scope: ScheduleScope::DedicatedThread,
            target_thread_id: None,
            work_mode: WorkMode::Act,
            enabled: true,
            error: None,
            seed_nl: None,
            nl_in_flight: false,
            nl_error: None,
            nl_generation: 0,
            seed_title: None,
            seed_trigger: None,
            seed_prompt: None,
            seed_max_runs: None,
        }
    }
}

#[must_use]
pub fn local_tz_offset_secs() -> i32 {
    Local::now().offset().local_minus_utc()
}

impl DesktopStore {
    /// 返回当前活动对话的只读摘要投影（空对话或无活动对话时返回 `None`）。
    #[must_use]
    pub fn active_thread_summary(&self) -> Option<ThreadSummarySnapshot> {
        let thread = self.active_thread()?;
        let timeline = self.active_timeline();
        let has_mission_activity =
            self.active_mission_snapshot.is_some() || !self.cloud_worker_tasks.is_empty();
        if timeline.is_empty() && !has_mission_activity {
            return None;
        }
        let project = self.active_project();
        let project_name = project.map(|p| p.name.as_str());
        let default_branch = project.map(|p| p.default_branch.as_str());
        let project_default_scenario = project
            .and_then(|p| self.project_default_scenarios.get(&p.id))
            .map(String::as_str);
        let diffs = self.active_diffs();
        let queued = self
            .queued_messages
            .get(&thread.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let tasks = self
            .thread_tasks
            .get(&thread.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let milestones = self
            .thread_milestones
            .get(&thread.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        Some(derive_thread_summary(
            thread,
            project_name,
            default_branch,
            project_default_scenario,
            diffs,
            timeline,
            queued,
            tasks,
            milestones,
            &self.scheduled_tasks,
            self.active_locale(),
        ))
    }

    /// 设置指定对话的生效 Harness 场景并静默持久化到 SQLite。
    pub fn set_thread_scenario(&mut self, thread_id: &str, scenario_id: &str) {
        let normalized = normalize_desktop_scenario_id(scenario_id);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            if t.scenario_id.as_deref() == Some(normalized.as_str()) {
                return;
            }
            t.scenario_id = Some(normalized);
            let clone = t.clone();
            let _ = self.db.upsert_thread(&clone);
        }
    }

    /// 设置当前活动对话的生效 Harness 场景并静默持久化到 SQLite。
    pub fn set_active_thread_scenario(&mut self, scenario_id: &str) {
        let Some(tid) = self.active_thread_id.clone() else {
            return;
        };
        self.set_thread_scenario(&tid, scenario_id);
    }

    /// 切换摘要面板三态并推进动画代次（静默持久化到 `desktop.toml`，不弹冗余 Toast）。
    pub fn set_summary_panel_mode(&mut self, mode: SummaryPanelMode) {
        if self.config.summary_panel_mode == mode {
            return;
        }
        self.summary_prev_mode = self.config.summary_panel_mode;
        self.config.summary_panel_mode = mode;
        self.summary_anim_generation = self.summary_anim_generation.wrapping_add(1);
        self.summary_expand.narrow_overlay_expanded = false;
        if mode != SummaryPanelMode::Expanded {
            self.summary_expand.quick_add_target = None;
        }
        let _ = self.config.save(&self.config_path);
    }

    /// 顶栏清单按钮 / 快捷键 `Cmd+Shift+S` 主切换：`Hidden | Pill -> Expanded`，`Expanded -> Hidden`。
    pub fn toggle_summary_panel_visibility(&mut self) {
        let next = match self.config.summary_panel_mode {
            SummaryPanelMode::Expanded => SummaryPanelMode::Hidden,
            SummaryPanelMode::Pill | SummaryPanelMode::Hidden => SummaryPanelMode::Expanded,
        };
        self.set_summary_panel_mode(next);
    }

    /// 折叠为紧凑胶囊（若当前已是胶囊则展开）。
    pub fn toggle_summary_pill(&mut self) {
        let next = match self.config.summary_panel_mode {
            SummaryPanelMode::Pill => SummaryPanelMode::Expanded,
            SummaryPanelMode::Expanded | SummaryPanelMode::Hidden => SummaryPanelMode::Pill,
        };
        self.set_summary_panel_mode(next);
    }

    /// 开关摘要面板内的单个模块并静默持久化到 `desktop.toml`。
    pub fn toggle_summary_section(&mut self, section: SummarySectionKind) {
        let s = &mut self.config.summary_sections;
        match section {
            SummarySectionKind::Diff => s.diff = !s.diff,
            SummarySectionKind::CurrentTask => s.current_task = !s.current_task,
            SummarySectionKind::MissionQueue => s.mission_queue = !s.mission_queue,
            SummarySectionKind::Subagents => s.subagents = !s.subagents,
            SummarySectionKind::BackgroundTasks => s.background_tasks = !s.background_tasks,
            SummarySectionKind::LiveViews => s.live_views = !s.live_views,
            SummarySectionKind::Artifacts => s.artifacts = !s.artifacts,
            SummarySectionKind::Schedule => s.schedule = !s.schedule,
            SummarySectionKind::NextSteps => s.next_steps = !s.next_steps,
            SummarySectionKind::Milestones => s.milestones = !s.milestones,
            SummarySectionKind::Outline => s.outline = !s.outline,
        }
        let _ = self.config.save(&self.config_path);
    }

    /// 合并运行时（ACP `Plan/PlanUpdate` 或 Native `update_plan`）下发的任务与里程碑，
    /// 保留用户手工创建的条目并持久化至 SQLite。
    pub fn apply_runtime_plan_update(
        &mut self,
        thread_id: &str,
        incoming_tasks: Vec<ThreadTaskItem>,
        incoming_milestones: Vec<ThreadMilestone>,
    ) {
        self.apply_runtime_plan_update_with_mode(thread_id, incoming_tasks, incoming_milestones, false);
    }

    /// 合并或整体替换运行时（Native `todo` / `update_plan` 或 ACP `Plan`）下发的任务与里程碑。
    /// 当 `replace_all` 为 `true`（`todo` 工具已与 `<session_dir>/todos.json` 合并并保留用户条目 `source`）时，
    /// 以入参列表为权威状态直接覆盖（支持清空与删除）。
    pub fn apply_runtime_plan_update_with_mode(
        &mut self,
        thread_id: &str,
        incoming_tasks: Vec<ThreadTaskItem>,
        incoming_milestones: Vec<ThreadMilestone>,
        replace_all: bool,
    ) {
        if replace_all {
            let _ = self.db.replace_thread_tasks(thread_id, &incoming_tasks);
            self.thread_tasks.insert(thread_id.to_owned(), incoming_tasks);
            self.mirror_thread_tasks_to_session_todos(thread_id);
        } else if !incoming_tasks.is_empty() {
            let user_kept: Vec<ThreadTaskItem> = self
                .thread_tasks
                .get(thread_id)
                .map(|existing| {
                    existing
                        .iter()
                        .filter(|t| t.source == TaskSource::User)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let mut merged = incoming_tasks;
            for ut in user_kept {
                if !merged.iter().any(|t| t.id == ut.id || t.title == ut.title) {
                    merged.push(ut);
                }
            }
            let _ = self.db.replace_thread_tasks(thread_id, &merged);
            self.thread_tasks.insert(thread_id.to_owned(), merged);
            self.mirror_thread_tasks_to_session_todos(thread_id);
        }

        if !incoming_milestones.is_empty() {
            let user_kept: Vec<ThreadMilestone> = self
                .thread_milestones
                .get(thread_id)
                .map(|existing| {
                    existing
                        .iter()
                        .filter(|m| m.source != MilestoneSource::Agent)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let mut merged = incoming_milestones;
            for um in user_kept {
                if !merged.iter().any(|m| m.id == um.id || m.title == um.title) {
                    merged.push(um);
                }
            }
            let _ = self.db.replace_thread_milestones(thread_id, &merged);
            self.thread_milestones.insert(thread_id.to_owned(), merged);
        }
    }

    /// 将当前线程任务清单镜像回写至 `<session_dir>/todos.json`，实现 Desktop 与 CLI/Agent 双向同步。
    pub fn mirror_thread_tasks_to_session_todos(&self, thread_id: &str) {
        if self.config.use_in_memory_db {
            return;
        }
        let dir = self.thread_session_dir(thread_id);
        let tasks = self
            .thread_tasks
            .get(thread_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        crate::state::live_turn::save_session_todos_tasks(&dir, tasks);
    }

    /// 为当前活动会话新增一条用户任务步骤（持久化 SQLite 并镜像 `todos.json`）。
    pub fn add_user_task(&mut self, raw_title: &str) -> Option<ThreadTaskItem> {
        let tid = self.active_thread_id.clone()?;
        let title = raw_title.trim();
        if title.is_empty() {
            return None;
        }
        let item = ThreadTaskItem {
            id: format!("task-{}", &Uuid::new_v4().to_string()[..8]),
            thread_id: tid.clone(),
            title: title.to_owned(),
            status: TaskStepStatus::Pending,
            source: TaskSource::User,
            detail: String::new(),
            updated_at_ms: Utc::now().timestamp_millis(),
        };
        let list = self.thread_tasks.entry(tid.clone()).or_default();
        list.push(item.clone());
        let _ = self.db.replace_thread_tasks(&tid, list);
        self.mirror_thread_tasks_to_session_todos(&tid);
        Some(item)
    }

    /// 切换任务完成态（`Pending|InProgress <-> Completed`）。
    pub fn toggle_task_status(&mut self, task_id: &str) -> bool {
        let Some(tid) = self.active_thread_id.clone() else {
            return false;
        };
        let Some(list) = self.thread_tasks.get_mut(&tid) else {
            return false;
        };
        let Some(item) = list.iter_mut().find(|t| t.id == task_id) else {
            return false;
        };
        item.status = item.status.next_toggle();
        item.updated_at_ms = Utc::now().timestamp_millis();
        let _ = self.db.replace_thread_tasks(&tid, list);
        self.mirror_thread_tasks_to_session_todos(&tid);
        true
    }

    /// 将指定任务设为当前进行中任务（其余进行中项回退为待办）。
    pub fn promote_task_to_current(&mut self, task_id: &str) -> bool {
        let Some(tid) = self.active_thread_id.clone() else {
            return false;
        };
        let Some(list) = self.thread_tasks.get_mut(&tid) else {
            return false;
        };
        if !list.iter().any(|t| t.id == task_id) {
            return false;
        }
        let now_ms = Utc::now().timestamp_millis();
        for item in list.iter_mut() {
            if item.id == task_id {
                item.status = TaskStepStatus::InProgress;
                item.updated_at_ms = now_ms;
            } else if item.status == TaskStepStatus::InProgress {
                item.status = TaskStepStatus::Pending;
                item.updated_at_ms = now_ms;
            }
        }
        let _ = self.db.replace_thread_tasks(&tid, list);
        self.mirror_thread_tasks_to_session_todos(&tid);
        true
    }

    /// 删除指定任务。
    pub fn remove_task(&mut self, task_id: &str) -> bool {
        let Some(tid) = self.active_thread_id.clone() else {
            return false;
        };
        let Some(list) = self.thread_tasks.get_mut(&tid) else {
            return false;
        };
        let before = list.len();
        list.retain(|t| t.id != task_id);
        let removed = list.len() != before;
        if removed {
            let _ = self.db.replace_thread_tasks(&tid, list);
            self.mirror_thread_tasks_to_session_todos(&tid);
        }
        removed
    }

    /// 清理当前活动会话所有已完成任务。
    pub fn clear_completed_tasks(&mut self) -> usize {
        let Some(tid) = self.active_thread_id.clone() else {
            return 0;
        };
        let Some(list) = self.thread_tasks.get_mut(&tid) else {
            return 0;
        };
        let before = list.len();
        list.retain(|t| t.status != TaskStepStatus::Completed);
        let removed = before.saturating_sub(list.len());
        if removed > 0 {
            let _ = self.db.replace_thread_tasks(&tid, list);
            self.mirror_thread_tasks_to_session_todos(&tid);
            self.summary_expand.completed_todos_expanded = false;
        }
        removed
    }

    /// 清空当前活动会话所有任务。
    pub fn clear_all_tasks(&mut self) -> usize {
        let Some(tid) = self.active_thread_id.clone() else {
            return 0;
        };
        let Some(list) = self.thread_tasks.get_mut(&tid) else {
            return 0;
        };
        let removed = list.len();
        if removed > 0 {
            list.clear();
            let _ = self.db.replace_thread_tasks(&tid, list);
            self.mirror_thread_tasks_to_session_todos(&tid);
            self.summary_expand.completed_todos_expanded = false;
        }
        removed
    }

    /// 为当前活动会话新增一条里程碑（持久化 SQLite）。
    pub fn add_milestone(&mut self, raw_title: &str) -> Option<ThreadMilestone> {
        let tid = self.active_thread_id.clone()?;
        let title = raw_title.trim();
        if title.is_empty() {
            return None;
        }
        let item = ThreadMilestone {
            id: format!("ms-{}", &Uuid::new_v4().to_string()[..8]),
            thread_id: tid.clone(),
            title: title.to_owned(),
            status: MilestoneStatus::Planned,
            source: MilestoneSource::User,
            checkpoint_git_ref: None,
            reached_at_ms: None,
        };
        let list = self.thread_milestones.entry(tid.clone()).or_default();
        list.push(item.clone());
        let _ = self.db.replace_thread_milestones(&tid, list);
        Some(item)
    }

    /// 轮转里程碑状态（`Planned -> Active -> Reached -> Planned`）。
    pub fn cycle_milestone_status(&mut self, milestone_id: &str) -> bool {
        let Some(tid) = self.active_thread_id.clone() else {
            return false;
        };
        let Some(list) = self.thread_milestones.get_mut(&tid) else {
            return false;
        };
        let Some(item) = list.iter_mut().find(|m| m.id == milestone_id) else {
            return false;
        };
        item.status = item.status.cycle_next();
        item.reached_at_ms = (item.status == MilestoneStatus::Reached)
            .then(|| Utc::now().timestamp_millis());
        let _ = self.db.replace_thread_milestones(&tid, list);
        true
    }

    /// 删除指定里程碑。
    pub fn remove_milestone(&mut self, milestone_id: &str) -> bool {
        let Some(tid) = self.active_thread_id.clone() else {
            return false;
        };
        let Some(list) = self.thread_milestones.get_mut(&tid) else {
            return false;
        };
        let before = list.len();
        list.retain(|m| m.id != milestone_id);
        let removed = list.len() != before;
        if removed {
            let _ = self.db.replace_thread_milestones(&tid, list);
        }
        removed
    }

    pub fn open_schedules_page(&mut self) {
        self.enter_schedules_page();
        self.schedule_page = SchedulePage::List;
        self.schedule_editor_return_to_workspace = false;
    }

    pub(crate) fn open_schedule_history(&mut self, scope: Option<ScheduleHistoryScope>) {
        self.enter_schedules_page();
        let history = &mut self.schedule_history;
        if history.scope != scope {
            history.filter = ScheduleHistoryFilter::All;
            history.selected = None;
            history.visible_limit = None;
            history.scope = scope;
        }
        history.focus_run_id = None;
        self.schedule_page = SchedulePage::History;
    }

    /// Navigate only; the recorded run identity is never used to launch a task.
    pub(crate) fn open_observed_schedule_run(&mut self, id: &str, run_id: Option<&str>) -> bool {
        let Some(task) = self.scheduled_tasks.iter().find(|task| task.id == id) else {
            return false;
        };
        let scope = ScheduleHistoryScope { id: task.id.clone(), title: task.title.clone() };
        self.open_schedule_history(Some(scope));
        self.schedule_history.filter = ScheduleHistoryFilter::All;
        self.schedule_history.selected = None;
        self.schedule_history.visible_limit = None;
        self.schedule_history.focus_run_id = run_id.map(str::to_owned);
        true
    }

    pub(crate) fn visible_daemon_schedule_history(&self) -> &[ScheduleRunRecord] {
        let matching = self.http_client.gateway_config().is_some_and(|gateway| {
            self.schedule_history_endpoint.as_deref() == Some(gateway.base_url.trim_end_matches('/'))
        });
        if matching { &self.schedule_recent_runs } else { &[] }
    }

    /// Open the focused editor directly for a new or existing schedule.
    /// When creating from the Schedules page (`editing_id == None`), defaults to a dedicated
    /// persistent thread so recurring runs never pollute unrelated conversations.
    pub fn open_schedule_editor(&mut self, editing_id: Option<String>) {
        self.open_schedule_editor_with_scope(editing_id, ScheduleScope::DedicatedThread);
    }

    /// Open the schedule editor from an active conversation (Summary Panel `+` / `/schedule`),
    /// defaulting to binding the active single-agent conversation (falling back to dedicated
    /// persistent thread if the active conversation is a multi-agent Room or absent).
    pub fn open_schedule_editor_for_active_thread(&mut self) {
        let active_single = self
            .active_thread()
            .filter(|t| !t.archived && !t.is_multi_agent_room())
            .map(|t| t.id.clone());
        let scope = if active_single.is_some() {
            ScheduleScope::ExistingThread
        } else {
            ScheduleScope::DedicatedThread
        };
        self.open_schedule_editor_with_scope(None, scope);
    }

    fn open_schedule_editor_with_scope(
        &mut self,
        editing_id: Option<String>,
        default_new_scope: ScheduleScope,
    ) {
        let entered_from_workspace = self.primary_mode == PrimaryMode::Workspace;
        self.enter_schedules_page();
        self.schedule_page = SchedulePage::Editor;
        self.schedule_editor_return_to_workspace = entered_from_workspace;
        self.schedule_advanced_open = false;
        let next_gen = self.schedule_draft.nl_generation.wrapping_add(1);
        let fallback_target = self
            .active_thread()
            .filter(|t| !t.archived && !t.is_multi_agent_room())
            .map(|t| t.id.clone())
            .or_else(|| {
                self.eligible_schedule_target_threads(
                    self.active_project().map(|p| p.id.as_str()),
                )
                .first()
                .map(|t| t.id.clone())
            });
        if let Some(id) = editing_id
            && let Some(existing) = self.scheduled_tasks.iter().find(|s| s.id == id).cloned()
        {
            let (trigger_kind, trigger_str) = match &existing.trigger {
                ScheduleTrigger::Once { run_at_ms } => (
                    ScheduleTriggerKind::Once,
                    // Always include YYYY-MM-DD so same-year edits round-trip cleanly through parse_datetime_or_delay_ms
                    format_local_datetime_full(*run_at_ms, existing.tz_offset_secs),
                ),
                ScheduleTrigger::Interval { every_secs } => {
                    let s = if every_secs % 3600 == 0 {
                        format!("{}h", every_secs / 3600)
                    } else if every_secs % 60 == 0 {
                        format!("{}m", every_secs / 60)
                    } else {
                        format!("{every_secs}s")
                    };
                    (ScheduleTriggerKind::Interval, s)
                }
                ScheduleTrigger::Cron { expr } => (ScheduleTriggerKind::Cron, expr.clone()),
            };
            let existing_valid_thread = existing.thread_id.as_deref().filter(|tid| {
                self.threads
                    .iter()
                    .any(|t| t.id == *tid && !t.archived && !t.is_multi_agent_room())
            });
            let (scope, target_thread_id) = match existing.effective_session_mode() {
                ScheduleSessionMode::NewThreadEachRun => {
                    (ScheduleScope::NewThreadEachRun, fallback_target)
                }
                ScheduleSessionMode::ReuseThread => {
                    if let Some(tid) = existing_valid_thread {
                        (ScheduleScope::ExistingThread, Some(tid.to_owned()))
                    } else {
                        (ScheduleScope::DedicatedThread, fallback_target)
                    }
                }
            };
            self.schedule_draft = ScheduleDraftState {
                editing_id: Some(existing.id),
                trigger_kind,
                scope,
                target_thread_id,
                work_mode: schedule_to_work_mode(existing.work_mode),
                enabled: existing.enabled,
                error: None,
                seed_nl: Some(String::new()),
                nl_in_flight: false,
                nl_error: None,
                nl_generation: next_gen,
                seed_title: Some(existing.title),
                seed_trigger: Some(trigger_str),
                seed_prompt: Some(existing.prompt),
                seed_max_runs: Some(
                    existing
                        .max_runs
                        .map(|m| m.to_string())
                        .unwrap_or_default(),
                ),
            };
        } else {
            let effective_scope = if default_new_scope == ScheduleScope::ExistingThread
                && fallback_target.is_none()
            {
                ScheduleScope::DedicatedThread
            } else {
                default_new_scope
            };
            self.schedule_draft = ScheduleDraftState {
                editing_id: None,
                trigger_kind: ScheduleTriggerKind::Interval,
                scope: effective_scope,
                target_thread_id: fallback_target,
                work_mode: self
                    .active_thread()
                    .map(|t| t.work_mode)
                    .unwrap_or(WorkMode::Act),
                enabled: true,
                error: None,
                seed_nl: Some(String::new()),
                nl_in_flight: false,
                nl_error: None,
                nl_generation: next_gen,
                seed_title: Some(String::new()),
                seed_trigger: Some("30m".to_owned()),
                seed_prompt: Some(String::new()),
                seed_max_runs: Some(String::new()),
            };
        }
    }

    fn enter_schedules_page(&mut self) {
        if self.primary_mode != PrimaryMode::Schedules {
            self.schedule_capture_workspace_scroll = self.primary_mode == PrimaryMode::Workspace;
            self.navigate_to_mode(PrimaryMode::Schedules, 0.0, false);
        }
    }

    pub fn close_schedule_editor(&mut self) {
        self.schedule_draft.nl_generation = self.schedule_draft.nl_generation.wrapping_add(1);
        self.schedule_draft.nl_in_flight = false;
        if self.schedule_editor_return_to_workspace {
            self.schedule_editor_return_to_workspace = false;
            self.leave_schedules_page();
        } else {
            self.open_schedules_page();
        }
    }

    pub fn leave_schedules_page(&mut self) {
        if self.primary_mode != PrimaryMode::Schedules {
            return;
        }
        self.schedule_capture_workspace_scroll = false;
        self.schedule_editor_return_to_workspace = false;
        self.schedule_draft.nl_generation = self.schedule_draft.nl_generation.wrapping_add(1);
        self.schedule_draft.nl_in_flight = false;
        self.schedule_draft.error = None;
        if self.navigate_page_back().is_none() {
            self.primary_mode = PrimaryMode::Workspace;
        }
    }

    /// Reloads endpoint-scoped schedules and receipt counters after switching or discovering a Gateway endpoint.
    pub fn reload_schedules_for_current_endpoint(&mut self) {
        let endpoint = self
            .http_client
            .gateway_config()
            .map(|cfg| cfg.base_url.trim_end_matches('/').to_owned());
        self.schedule_daemon_confirmed = false;
        self.schedule_claim_in_flight = false;
        self.schedule_receipts_in_flight = false;
        self.schedule_offline_sync_in_flight = false;
        self.schedule_mutations_in_flight.clear();
        self.schedule_history_endpoint = None;
        self.schedule_recent_runs.clear();
        self.offline_dirty_schedule_ids.clear();
        if let Some(ref ep) = endpoint {
            self.scheduled_tasks = self
                .db
                .load_owned_schedules(Some(ep), false)
                .unwrap_or_default();
            if let Ok(pending) = self.db.load_owned_schedules(Some(ep), true) {
                self.offline_dirty_schedule_ids
                    .extend(pending.into_iter().map(|t| t.id));
            }
            self.schedule_receipts_waiting = self
                .db
                .load_schedule_receipts(ep)
                .map_or(0, |r| r.len());
        } else {
            self.scheduled_tasks = self
                .db
                .load_owned_schedules(None, false)
                .unwrap_or_default();
            self.schedule_receipts_waiting = 0;
        }
    }

    /// 将来自 `qioqiod` 的全量定时任务快照镜像至本地内存与 SQLite；
    /// 保留尚未同步的离线新建任务并返回待推送队列，防止重连时静默丢失离线排程。
    pub fn apply_daemon_schedules_snapshot(
        &mut self,
        schedules: Vec<ScheduledTask>,
        recent_runs: Vec<ScheduleRunRecord>,
    ) -> Vec<ScheduledTask> {
        if self.http_client.gateway_config().is_none() {
            return Vec::new();
        }
        let daemon_ids: std::collections::HashSet<&str> =
            schedules.iter().map(|t| t.id.as_str()).collect();
        let gateway = self.http_client.gateway_config();
        let endpoint = gateway.as_ref().map(|cfg| cfg.base_url.trim_end_matches('/'));
        let pending_push: Vec<_> = endpoint.and_then(|endpoint| self.db.load_owned_schedules(Some(endpoint), true).ok())
            .unwrap_or_default().into_iter()
            .filter(|task| !daemon_ids.contains(task.id.as_str())).collect();
        if let Some(endpoint) = endpoint {
            for task in &schedules {
                if let Err(err) = self.db.save_daemon_schedule_cache(endpoint, task, false) {
                    tracing::warn!(%err, "could not persist daemon schedule cache");
                }
            }
            let _ = self.db.prune_daemon_schedule_cache(endpoint, &schedules);
        }
        self.offline_dirty_schedule_ids.retain(|id| !daemon_ids.contains(id.as_str()));
        let mut merged = schedules;
        merged.extend(pending_push.iter().cloned());
        self.scheduled_tasks = merged;
        self.observe_daemon_schedule_failures(endpoint, &recent_runs);
        self.schedule_history_endpoint = endpoint.map(str::to_owned);
        self.schedule_recent_runs = recent_runs;
        self.materialize_and_reconcile_schedule_threads();
        pending_push
    }

    pub(super) fn cache_authoritative_schedule(&mut self, task: ScheduledTask) {
        if let Some(gateway) = self.http_client.gateway_config() {
            let result = self.db.save_daemon_schedule_cache(gateway.base_url.trim_end_matches('/'), &task, false);
            if let Err(err) = result {
                tracing::warn!(%err, "could not save daemon schedule");
                return;
            }
            self.scheduled_tasks.retain(|item| item.id != task.id);
            self.scheduled_tasks.push(task);
        }
    }

    /// 本地新增或更新单条定时任务并持久化至 SQLite。
    pub fn upsert_local_schedule(&mut self, task: ScheduledTask) {
        if let Err(err) = self.db.upsert_scheduled_task(&task) {
            let locale = self.active_locale();
            self.push_toast(ToastLevel::Warning, tr(locale, "Schedule was not saved", "定时任务未保存"), Some(err.to_string()));
            return;
        }
        self.scheduled_tasks.retain(|existing| existing.id != task.id);
        self.scheduled_tasks.push(task);
    }

    /// 本地删除定时任务并持久化至 SQLite。
    pub fn remove_local_schedule(&mut self, id: &str) {
        if let Err(err) = self.db.delete_scheduled_task(id) {
            let locale = self.active_locale();
            self.push_toast(ToastLevel::Warning, tr(locale, "Schedule was not deleted locally", "未能删除本地定时任务"), Some(err.to_string()));
            return;
        }
        self.scheduled_tasks.retain(|s| s.id != id);
        self.offline_dirty_schedule_ids.remove(id);
    }

    /// 本地模式启动恢复：重置崩溃/退出遗留的 `Running`/`Queued` 僵死任务，并执行防惊群过期校准。
    pub fn calibrate_local_missed_schedules(&mut self, now_ms: i64) {
        if self.http_client.gateway_config().is_some() { return; }
        let Ok(local_tasks) = self.db.load_owned_schedules(None, false) else { return; };
        self.scheduled_tasks = local_tasks;
        let before = self.scheduled_tasks.clone();
        let mut dirty = false;
        for task in &mut self.scheduled_tasks {
            if matches!(
                task.last_status,
                ScheduleRunStatus::Running | ScheduleRunStatus::Queued
            ) {
                task.last_status = ScheduleRunStatus::Failed;
                task.last_error = Some("Run outcome unknown after desktop restart; schedule paused".to_owned());
                task.updated_at_ms = now_ms;
                task.active_run_id = None;
                task.enabled = false;
                task.next_run_at_ms = None;
                dirty = true;
            }
            if !task.enabled {
                continue;
            }
            if let Some(next_ms) = task.next_run_at_ms
                && now_ms.saturating_sub(next_ms) > qioqio_contract::MISSED_RUN_GRACE_MS
            {
                task.last_status = ScheduleRunStatus::Missed;
                task.next_run_at_ms =
                    compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs);
                if task.next_run_at_ms.is_none() {
                    task.enabled = false;
                }
                task.updated_at_ms = now_ms;
                dirty = true;
            }
        }
        if dirty {
            let _ = self.persist_local_schedule_changes(before, None);
        }
    }

    /// 本地离线模式下认领已到期的启用任务（先执行运行期僵死 `Running` 自愈与休眠唤醒防惊群校准）。
    pub fn claim_due_local_schedules(&mut self, now_ms: i64) -> Vec<ScheduledTask> {
        if self.http_client.gateway_config().is_some() { return Vec::new(); }
        let Ok(local_tasks) = self.db.load_owned_schedules(None, false) else { return Vec::new(); };
        self.scheduled_tasks = local_tasks;
        let before = self.scheduled_tasks.clone();
        let mut dirty = false;
        for task in &mut self.scheduled_tasks {
            if matches!(task.last_status, ScheduleRunStatus::Running | ScheduleRunStatus::Queued) {
                let started = task.last_run_at_ms.unwrap_or(task.updated_at_ms);
                if now_ms.saturating_sub(started) > STALE_RUNNING_TIMEOUT_MS {
                    task.last_status = ScheduleRunStatus::Failed;
                    task.last_error = Some("Run outcome unknown after timeout; schedule paused".to_owned());
                    task.updated_at_ms = now_ms;
                    task.active_run_id = None;
                    task.enabled = false;
                    task.next_run_at_ms = None;
                    dirty = true;
                }
            }
            if task.enabled
                && task.active_run_id.is_none()
                && !matches!(
                    task.last_status,
                    ScheduleRunStatus::Running | ScheduleRunStatus::Queued
                )
                && let Some(next_ms) = task.next_run_at_ms
                && now_ms.saturating_sub(next_ms) > qioqio_contract::MISSED_RUN_GRACE_MS
            {
                task.last_status = ScheduleRunStatus::Missed;
                task.next_run_at_ms =
                    compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs);
                if task.next_run_at_ms.is_none() {
                    task.enabled = false;
                }
                task.updated_at_ms = now_ms;
                dirty = true;
            }
        }

        let mut claimed = Vec::new();
        for task in &mut self.scheduled_tasks {
            if !task.enabled || task.active_run_id.is_some() || matches!(task.last_status, ScheduleRunStatus::Running | ScheduleRunStatus::Queued) {
                continue;
            }
            if task.next_run_at_ms.is_some_and(|next| next <= now_ms) {
                task.last_run_at_ms = Some(now_ms);
                task.last_status = ScheduleRunStatus::Running;
                task.active_run_id = Some(format!("local-run-{}", Uuid::new_v4()));
                task.last_error = None;
                task.run_count = task.run_count.saturating_add(1);
                task.updated_at_ms = now_ms;
                let hit_cap = task.max_runs.is_some_and(|c| task.run_count >= c);
                if hit_cap || matches!(task.trigger, ScheduleTrigger::Once { .. }) {
                    task.enabled = false;
                    task.next_run_at_ms = None;
                } else {
                    task.next_run_at_ms =
                        compute_next_run_ms(&task.trigger, now_ms, task.tz_offset_secs);
                    if task.next_run_at_ms.is_none() {
                        task.enabled = false;
                    }
                }
                claimed.push(task.clone());
                dirty = true;
            }
        }
        if dirty && !self.persist_local_schedule_changes(before, Some(qioqio_contract::ScheduleRunOrigin::Timer)) {
            return Vec::new();
        }
        claimed
    }

    fn persist_local_schedule_changes(
        &mut self, before: Vec<ScheduledTask>, origin: Option<qioqio_contract::ScheduleRunOrigin>,
    ) -> bool {
        let changes: Vec<_> = before.iter().zip(&self.scheduled_tasks)
            .filter(|(prior, next)| prior != next).collect();
        if let Err(err) = self.db.update_local_schedule_states(&changes, origin) {
            self.scheduled_tasks = self.db.load_owned_schedules(None, false).unwrap_or(before);
            let locale = self.active_locale();
            self.push_toast(ToastLevel::Warning, tr(locale, "Schedule state was not saved", "定时任务状态未保存"), Some(err.to_string()));
            return false;
        }
        if changes.iter().any(|(prior, next)| {
            next.active_run_id.as_deref().or(prior.active_run_id.as_deref())
                .is_some_and(|id| id.starts_with("local-run-"))
                || (next.last_status == ScheduleRunStatus::Missed && next.next_run_at_ms != prior.next_run_at_ms)
        }) {
            self.refresh_local_schedule_history();
        }
        true
    }

    pub(crate) fn refresh_local_schedule_history(&mut self) {
        let Ok(mut records) = self.db.load_local_schedule_runs() else {
            return;
        };
        // The local runtime may provide an in-session summary in addition to the
        // durable timestamps, outcome, and error. Do not discard it on a refresh.
        for record in &mut records {
            if record.summary.is_none()
                && let Some(previous) = self.schedule_local_recent_runs.iter().find(|previous| {
                    previous.id == record.id && previous.schedule_id == record.schedule_id
                })
            {
                record.summary.clone_from(&previous.summary);
            }
        }
        self.schedule_local_recent_runs = records;
    }

    fn claim_local_schedule_now(&mut self, id: &str, now_ms: i64) -> Option<ScheduledTask> {
        let before = self.scheduled_tasks.clone();
        let task = self.scheduled_tasks.iter_mut().find(|task| task.id == id)?;
        if task.active_run_id.is_some() || matches!(task.last_status, ScheduleRunStatus::Running | ScheduleRunStatus::Queued) {
            return None;
        }
        task.active_run_id = Some(format!("local-run-{}", Uuid::new_v4()));
        task.last_status = ScheduleRunStatus::Running;
        task.last_error = None;
        task.last_run_at_ms = Some(now_ms);
        task.run_count = task.run_count.saturating_add(1);
        task.updated_at_ms = now_ms;
        if task.max_runs.is_some_and(|c| task.run_count >= c) {
            task.enabled = false;
            task.next_run_at_ms = None;
        }
        let claimed = task.clone();
        self.persist_local_schedule_changes(before, Some(qioqio_contract::ScheduleRunOrigin::Manual)).then_some(claimed)
    }


    /// 构造基于当前弹窗输入值的 `ScheduleTrigger`（用于表单提交与“未来 3 次触发预览”）。
    pub fn parse_draft_trigger(
        kind: ScheduleTriggerKind,
        raw_expr: &str,
        now_ms: i64,
        tz_offset_secs: i32,
    ) -> Result<ScheduleTrigger, String> {
        Self::parse_draft_trigger_with_enabled(kind, raw_expr, now_ms, tz_offset_secs, true)
    }

    /// 构造 `ScheduleTrigger`，按 `enabled` 决定是否允许已过去时间的 `Once` 规则（编辑已暂停/已完成任务时放行）。
    pub fn parse_draft_trigger_with_enabled(
        kind: ScheduleTriggerKind,
        raw_expr: &str,
        now_ms: i64,
        tz_offset_secs: i32,
        enabled: bool,
    ) -> Result<ScheduleTrigger, String> {
        let trimmed = raw_expr.trim();
        match kind {
            ScheduleTriggerKind::Once => {
                let run_at_ms = parse_datetime_or_delay_ms(trimmed, now_ms, tz_offset_secs)?;
                let trig = ScheduleTrigger::Once { run_at_ms };
                trig.validate_for_schedule(now_ms, enabled)?;
                Ok(trig)
            }
            ScheduleTriggerKind::Interval => {
                let every_secs = parse_relative_delay_secs(trimmed)?;
                let trig = ScheduleTrigger::Interval { every_secs };
                trig.validate()?;
                Ok(trig)
            }
            ScheduleTriggerKind::Cron => {
                let trig = ScheduleTrigger::Cron {
                    expr: trimmed.to_owned(),
                };
                trig.validate()?;
                Ok(trig)
            }
        }
    }

    /// 将当前会话上下文与草稿拼装为 `CreateScheduleRequest`（自动继承当前对话的模型/场景/执行器）。
    pub fn build_create_schedule_request(
        &self,
        raw_title: &str,
        raw_trigger: &str,
        raw_prompt: &str,
        raw_max_runs: &str,
    ) -> Result<CreateScheduleRequest, String> {
        let prompt = raw_prompt.trim();
        if prompt.is_empty() {
            return Err(tr(
                self.active_locale(),
                "Prompt cannot be empty",
                "执行指令不能为空",
            )
            .to_owned());
        }
        let max_runs = if raw_max_runs.trim().is_empty() {
            None
        } else {
            let parsed = raw_max_runs.trim().parse::<u64>().map_err(|_| {
                tr(
                    self.active_locale(),
                    "Max runs must be a positive integer",
                    "最大运行次数须为正整数",
                )
                .to_owned()
            })?;
            if parsed == 0 {
                return Err(tr(
                    self.active_locale(),
                    "Max runs must be at least 1",
                    "最大运行次数至少为 1",
                )
                .to_owned());
            }
            Some(parsed)
        };
        let title = if raw_title.trim().is_empty() {
            prompt.chars().take(36).collect::<String>()
        } else {
            raw_title.trim().to_owned()
        };
        let now_ms = Utc::now().timestamp_millis();
        let tz = local_tz_offset_secs();
        let trigger = Self::parse_draft_trigger_with_enabled(
            self.schedule_draft.trigger_kind,
            raw_trigger,
            now_ms,
            tz,
            self.schedule_draft.enabled,
        )?;

        let existing_task = self
            .schedule_draft
            .editing_id
            .as_deref()
            .and_then(|eid| self.scheduled_tasks.iter().find(|t| t.id == eid));

        let (session_mode, thread_id) = match self.schedule_draft.scope {
            ScheduleScope::DedicatedThread => (ScheduleSessionMode::ReuseThread, None),
            ScheduleScope::ExistingThread => {
                let target_tid = self
                    .schedule_draft
                    .target_thread_id
                    .as_deref()
                    .filter(|tid| {
                        self.threads
                            .iter()
                            .any(|t| t.id == *tid && !t.archived && !t.is_multi_agent_room())
                    })
                    .map(str::to_owned);
                let Some(tid) = target_tid else {
                    return Err(tr(
                        self.active_locale(),
                        "Select an existing single-agent conversation, or choose Dedicated thread.",
                        "请选择一个已有的单人对话，或改选「新建专属持久对话」。",
                    )
                    .to_owned());
                };
                (ScheduleSessionMode::ReuseThread, Some(tid))
            }
            ScheduleScope::NewThreadEachRun => (ScheduleSessionMode::NewThreadEachRun, None),
        };
        let target_thread = thread_id
            .as_deref()
            .and_then(|tid| self.threads.iter().find(|t| t.id == tid));
        let preserve_existing_binding = existing_task.is_some() && target_thread.is_none();
        let fallback_thread = target_thread.or_else(|| self.active_thread());
        let project_id = if preserve_existing_binding {
            existing_task
                .map(|t| t.project_id.clone())
                .unwrap_or_default()
        } else {
            fallback_thread
                .map(|t| t.project_id.clone())
                .or_else(|| self.active_project().map(|p| p.id.clone()))
                .unwrap_or_default()
        };
        let project_root = if preserve_existing_binding {
            existing_task.and_then(|t| t.project_root.clone())
        } else {
            thread_id
                .as_deref()
                .and_then(|tid| self.workdir_for_thread(tid))
                .or_else(|| self.active_workdir())
                .map(|p| p.display().to_string())
        };
        let session_dir = thread_id
            .as_deref()
            .map(|tid| self.thread_session_dir(tid).display().to_string());
        let model = if preserve_existing_binding {
            existing_task.and_then(|t| t.model.clone())
        } else {
            fallback_thread
                .map(|t| t.model_id.clone())
                .filter(|m| !m.trim().is_empty())
        };
        let profile = if preserve_existing_binding {
            existing_task.and_then(|t| t.profile.clone())
        } else {
            fallback_thread.and_then(|t| t.scenario_id.clone())
        };
        let executor = if preserve_existing_binding {
            existing_task.and_then(|t| t.executor.clone())
        } else {
            thread_id
                .as_deref()
                .map(|tid| self.thread_agent_backend(tid))
                .unwrap_or(self.active_agent_backend)
                .executor_flag()
                .map(str::to_owned)
        };
        Ok(CreateScheduleRequest {
            id: None,
            project_id,
            project_root,
            thread_id,
            session_dir,
            session_mode: Some(session_mode),
            title,
            prompt: prompt.to_owned(),
            trigger,
            work_mode: work_mode_to_schedule(self.schedule_draft.work_mode),
            enabled: self.schedule_draft.enabled,
            tz_offset_secs: tz,
            max_runs,
            model,
            provider: None,
            profile,
            executor,
            max_retries: 0,
            retry_backoff_secs: None,
            webhook_url: None,
        })
    }

    /// 若当前线程还没有任务或 `<session_dir>/todos.json` 在外部被更新得更新，同步回 SQLite。
    pub fn sync_cli_todos_if_empty(&mut self, thread_id: &str) {
        let dir = self.thread_session_dir(thread_id);
        let Some(file_mtime_ms) = crate::state::live_turn::session_todos_mtime_ms(&dir) else {
            return;
        };
        let existing_latest = self.thread_tasks.get(thread_id).and_then(|list| {
            (!list.is_empty()).then(|| list.iter().map(|t| t.updated_at_ms).max().unwrap_or(0))
        });
        if let Some(latest_ms) = existing_latest
            && file_mtime_ms <= latest_ms.saturating_add(1_000)
        {
            return;
        }
        let cli_tasks = crate::state::live_turn::load_session_todos_tasks(thread_id, &dir);
        if !cli_tasks.is_empty() || existing_latest.is_some() {
            let _ = self.db.replace_thread_tasks(thread_id, &cli_tasks);
            self.thread_tasks.insert(thread_id.to_owned(), cli_tasks);
        }
    }
}

impl AppState {
    /// 从 `qioqiod` 拉取最新定时任务列表并镜像至本地 SQLite。
    pub fn refresh_schedules_from_daemon(&self, cx: &mut Context<Self>) {
        let Some(gateway) = self.store.http_client.gateway_config() else { return; };
        if self.store.schedule_claim_in_flight { return; }
        let endpoint = gateway.base_url.trim_end_matches('/').to_owned();
        let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let _ = tx.send(client.list_schedules().await);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if this.store.schedule_claim_in_flight || !this.store.http_client.gateway_config()
                        .is_some_and(|cfg| cfg.base_url.trim_end_matches('/') == endpoint) { return; }
                    this.store.schedule_daemon_confirmed = true;
                    this.store.apply_daemon_schedules_snapshot(snap.schedules, snap.recent_runs);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// 切换 Gateway 端点后重置端点的缓存视图并拉取新端点的定时任务快照。
    pub fn on_gateway_endpoint_changed(&mut self, cx: &mut Context<Self>) {
        self.store.reload_schedules_for_current_endpoint();
        self.refresh_schedules_from_daemon(cx);
    }

    /// 将离线期间在本地创建的定时任务增量补推至已重连的 `qioqiod`。
    fn sync_offline_schedules_to_daemon(
        &mut self,
        pending: Vec<ScheduledTask>,
        cx: &mut Context<Self>,
    ) {
        if pending.is_empty() || self.store.schedule_offline_sync_in_flight {
            return;
        }
        let Some(gateway) = self.store.http_client.gateway_config() else {
            return;
        };
        let endpoint = gateway.base_url.trim_end_matches('/').to_owned();
        let Some(client) = self.store.http_client.for_schedule_endpoint(&endpoint) else {
            return;
        };
        self.store.schedule_offline_sync_in_flight = true;
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let mut synced: Vec<ScheduledTask> = Vec::new();
            let mut rejected: Vec<(ScheduledTask, String)> = Vec::new();
            for task in pending {
                let req = CreateScheduleRequest {
                    id: Some(task.id.clone()),
                    project_id: task.project_id.clone(),
                    project_root: task.project_root.clone(),
                    thread_id: task.thread_id.clone(),
                    session_dir: task.session_dir.clone(),
                    session_mode: task.session_mode,
                    title: task.title.clone(),
                    prompt: task.prompt.clone(),
                    trigger: task.trigger.clone(),
                    work_mode: task.work_mode,
                    enabled: task.enabled,
                    tz_offset_secs: task.tz_offset_secs,
                    max_runs: task.max_runs,
                    model: task.model.clone(),
                    provider: task.provider.clone(),
                    profile: task.profile.clone(),
                    executor: task.executor.clone(),
                    max_retries: task.max_retries,
                    retry_backoff_secs: task.retry_backoff_secs,
                    webhook_url: task.webhook_url.clone(),
                };
                match client.create_schedule(&req).await {
                    Ok(created) => synced.push(created),
                    Err(err) => {
                        let msg = err.to_string();
                        if msg.contains("HTTP 4") || msg.contains(" 400") || msg.contains(" 422") {
                            rejected.push((task, msg));
                        }
                    }
                }
            }
            let _ = tx.send((synced, rejected));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = rx.await;
            let _ = weak.update(cx, |this, cx| {
                this.store.schedule_offline_sync_in_flight = false;
                let Ok((synced, rejected)) = result else {
                    return;
                };
                let same_endpoint = this
                    .store
                    .http_client
                    .gateway_config()
                    .is_some_and(|cfg| cfg.base_url.trim_end_matches('/') == endpoint);
                for created in synced {
                    let _ = this
                        .store
                        .db
                        .save_daemon_schedule_cache(&endpoint, &created, false);
                    this.store.offline_dirty_schedule_ids.remove(&created.id);
                    if same_endpoint {
                        this.store.scheduled_tasks.retain(|item| item.id != created.id);
                        this.store.scheduled_tasks.push(created);
                    }
                }
                for (mut bad, err_msg) in rejected {
                    bad.enabled = false;
                    bad.next_run_at_ms = None;
                    bad.last_status = ScheduleRunStatus::Failed;
                    bad.last_error = Some(err_msg.clone());
                    let _ = this
                        .store
                        .db
                        .save_daemon_schedule_cache(&endpoint, &bad, false);
                    this.store.offline_dirty_schedule_ids.remove(&bad.id);
                    if same_endpoint {
                        this.store.scheduled_tasks.retain(|item| item.id != bad.id);
                        this.store.scheduled_tasks.push(bad.clone());
                        let loc = this.store.active_locale();
                        this.store.push_toast(
                            ToastLevel::Warning,
                            tr(
                                loc,
                                "Offline schedule could not sync",
                                "离线创建的定时任务无法同步",
                            ),
                            Some(format!("{}: {err_msg}", bad.title)),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 提交弹窗表单（新建或更新定时任务）：`qioqiod` 在线时走 Control API，否则本地 SQLite 落盘。
    pub fn submit_schedule_draft_live(
        &mut self,
        raw_title: String,
        raw_trigger: String,
        raw_prompt: String,
        raw_max_runs: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut req = match self.store.build_create_schedule_request(
            &raw_title,
            &raw_trigger,
            &raw_prompt,
            &raw_max_runs,
        ) {
            Ok(r) => r,
            Err(err) => {
                self.store.schedule_draft.error = Some(err);
                cx.notify();
                return false;
            }
        };
        self.store.schedule_draft.error = None;
        if self.store.schedule_draft.scope == ScheduleScope::DedicatedThread
            && req.thread_id.is_none()
        {
            let backend = req
                .executor
                .as_deref()
                .and_then(AgentBackend::from_alias)
                .unwrap_or(self.store.active_agent_backend);
            let new_tid = self.store.create_dedicated_schedule_thread(
                None,
                (!req.project_id.is_empty()).then_some(req.project_id.as_str()),
                &req.title,
                req.model.as_deref(),
                req.profile.as_deref(),
                Some(backend),
                schedule_to_work_mode(req.work_mode),
            );
            req.project_root = self
                .store
                .workdir_for_thread(&new_tid)
                .map(|p| p.display().to_string())
                .or(req.project_root);
            req.session_dir = Some(self.store.thread_session_dir(&new_tid).display().to_string());
            req.thread_id = Some(new_tid);
            req.session_mode = Some(ScheduleSessionMode::ReuseThread);
        }
        if let Some(editing_id) = self.store.schedule_draft.editing_id.clone() {
            let upd = UpdateScheduleRequest {
                title: Some(req.title),
                prompt: Some(req.prompt),
                trigger: Some(req.trigger),
                work_mode: Some(req.work_mode),
                enabled: Some(req.enabled),
                tz_offset_secs: Some(req.tz_offset_secs),
                max_runs: Some(req.max_runs),
                thread_id: Some(req.thread_id),
                project_root: Some(req.project_root),
                session_dir: Some(req.session_dir),
                session_mode: req.session_mode,
                model: Some(req.model),
                profile: Some(req.profile),
                executor: Some(req.executor),
                ..UpdateScheduleRequest::default()
            };
            self.update_schedule_live(editing_id, upd, cx);
        } else {
            self.create_schedule_live(req, cx);
        }
        self.store.close_schedule_editor();
        cx.notify();
        true
    }

    /// 创建定时任务（优先同步 `qioqiod`，离线自动落本地 SQLite）。
    pub fn create_schedule_live(&mut self, mut req: CreateScheduleRequest, cx: &mut Context<Self>) {
        // A timeout may hide a successful daemon write. Retrying must use the same ID.
        let id = req
            .id
            .get_or_insert_with(|| format!("sched-{}", Uuid::new_v4()))
            .clone();
        let now_ms = Utc::now().timestamp_millis();
        if let Some(gateway) = self.store.http_client.gateway_config() {
            let endpoint = gateway.base_url.trim_end_matches('/').to_owned();
            let Some(client) = self.store.http_client.for_schedule_endpoint(&endpoint) else {
                self.create_schedule_local_fallback_for_endpoint(req, now_ms, Some(&endpoint));
                cx.notify();
                return;
            };
            self.store.schedule_mutations_in_flight.insert(id.clone());
            let rt = self.store.runtime.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let req_clone = req.clone();
            rt.spawn(async move {
                let _ = tx.send(client.create_schedule(&req_clone).await);
            });
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                if let Ok(res) = rx.await {
                    let _ = weak.update(cx, |this, cx| {
                        this.store.schedule_mutations_in_flight.remove(&id);
                        let same_endpoint = this
                            .store
                            .http_client
                            .gateway_config()
                            .is_some_and(|cfg| cfg.base_url.trim_end_matches('/') == endpoint);
                        match res {
                            Ok(created) => {
                                let _ = this.store.db.save_daemon_schedule_cache(
                                    &endpoint, &created, false,
                                );
                                if same_endpoint {
                                    this.store
                                        .scheduled_tasks
                                        .retain(|item| item.id != created.id);
                                    this.store.scheduled_tasks.push(created);
                                }
                            }
                            Err(_) => {
                                if same_endpoint {
                                    this.store.schedule_daemon_confirmed = false;
                                }
                                // Daemon 无法确认时只暂存计划到对应端点，不接管执行。
                                this.create_schedule_local_fallback_for_endpoint(
                                    req,
                                    now_ms,
                                    Some(&endpoint),
                                );
                            }
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
            cx.notify();
            return;
        }

        self.create_schedule_local_fallback_for_endpoint(req, now_ms, None);
        cx.notify();
    }

    fn create_schedule_local_fallback_for_endpoint(
        &mut self,
        req: CreateScheduleRequest,
        now_ms: i64,
        pinned_endpoint: Option<&str>,
    ) {
        let locale = self.store.active_locale();
        let next_run_at_ms = if req.enabled {
            compute_next_run_ms(&req.trigger, now_ms, req.tz_offset_secs)
        } else {
            None
        };
        let task = ScheduledTask {
            id: req
                .id
                .unwrap_or_else(|| format!("sched-{}", &Uuid::new_v4().to_string()[..8])),
            project_id: req.project_id,
            project_root: req.project_root,
            thread_id: req.thread_id,
            session_dir: req.session_dir,
            session_mode: req.session_mode,
            title: req.title.clone(),
            prompt: req.prompt,
            trigger: req.trigger,
            work_mode: req.work_mode,
            enabled: req.enabled && next_run_at_ms.is_some(),
            tz_offset_secs: req.tz_offset_secs,
            next_run_at_ms,
            last_run_at_ms: None,
            active_run_id: None,
            last_status: ScheduleRunStatus::Idle,
            last_error: None,
            run_count: 0,
            max_runs: req.max_runs,
            model: req.model,
            provider: req.provider,
            profile: req.profile,
            executor: req.executor,
            max_retries: req.max_retries,
            retry_count: 0,
            retry_backoff_secs: req.retry_backoff_secs,
            webhook_url: req.webhook_url,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let active_endpoint = self
            .store
            .http_client
            .gateway_config()
            .map(|cfg| cfg.base_url.trim_end_matches('/').to_owned());
        let target_endpoint = pinned_endpoint.or(active_endpoint.as_deref());
        if let Some(endpoint) = target_endpoint {
            if let Err(err) = self.store.db.save_daemon_schedule_cache(endpoint, &task, true) {
                self.store.push_toast(ToastLevel::Warning, tr(locale, "Schedule was not saved", "定时任务未保存"), Some(err.to_string()));
                return;
            }
            if active_endpoint.as_deref() == Some(endpoint) {
                self.store.offline_dirty_schedule_ids.insert(task.id.clone());
                self.store.scheduled_tasks.retain(|item| item.id != task.id);
                self.store.scheduled_tasks.push(task);
            }
        } else {
            if let Err(err) = self.store.db.upsert_scheduled_task(&task) {
                self.store.push_toast(ToastLevel::Warning, tr(locale, "Schedule was not saved", "定时任务未保存"), Some(err.to_string()));
                return;
            }
            self.store.scheduled_tasks.retain(|item| item.id != task.id);
            self.store.scheduled_tasks.push(task);
        }
    }

    /// 更新定时任务（含暂停/恢复）。
    pub fn update_schedule_live(
        &mut self,
        id: String,
        req: UpdateScheduleRequest,
        cx: &mut Context<Self>,
    ) {
        if let Some(gateway) = self.store.http_client.gateway_config() {
            let endpoint = gateway.base_url.trim_end_matches('/').to_owned();
            let Some(client) = self.store.http_client.for_schedule_endpoint(&endpoint) else {
                return;
            };
            self.store.schedule_mutations_in_flight.insert(id.clone());
            let rt = self.store.runtime.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let target_id = id.clone();
            rt.spawn(async move {
                let _ = tx.send(client.update_schedule(&target_id, &req).await);
            });
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let response = rx.await;
                let _ = weak.update(cx, |this, cx| {
                    this.store.schedule_mutations_in_flight.remove(&id);
                    let same_endpoint = this
                        .store
                        .http_client
                        .gateway_config()
                        .is_some_and(|cfg| cfg.base_url.trim_end_matches('/') == endpoint);
                    match response {
                        Ok(Ok(updated)) => {
                            let _ = this.store.db.save_daemon_schedule_cache(
                                &endpoint, &updated, false,
                            );
                            this.store.offline_dirty_schedule_ids.remove(&updated.id);
                            if same_endpoint {
                                this.store
                                    .scheduled_tasks
                                    .retain(|item| item.id != updated.id);
                                this.store.scheduled_tasks.push(updated);
                            }
                        }
                        Ok(Err(err)) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Warning,
                                tr(locale, "Schedule change not confirmed", "定时任务修改未确认"),
                                Some(err.to_string()),
                            );
                        }
                        Err(_) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Warning,
                                tr(locale, "Schedule change not confirmed", "定时任务修改未确认"),
                                None,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let now_ms = Utc::now().timestamp_millis();
        // 先乐观更新本地，确保 UI 零延迟响应
        if let Some(existing) = self.store.scheduled_tasks.iter().find(|s| s.id == id).cloned() {
            let mut next = existing;
            if let Some(ref t) = req.title {
                next.title = t.clone();
            }
            if let Some(ref p) = req.prompt {
                next.prompt = p.clone();
            }
            if let Some(ref tr_val) = req.trigger {
                next.trigger = tr_val.clone();
                next.retry_count = 0;
            }
            if let Some(wm) = req.work_mode {
                next.work_mode = wm;
            }
            if let Some(en) = req.enabled {
                next.enabled = en;
                if en {
                    next.retry_count = 0;
                }
            }
            if let Some(tz) = req.tz_offset_secs {
                next.tz_offset_secs = tz;
            }
            if let Some(ref tid) = req.thread_id {
                next.thread_id = tid.clone();
            }
            if let Some(ref sdir) = req.session_dir {
                next.session_dir = sdir.clone();
            }
            if let Some(ref root) = req.project_root {
                next.project_root = root.clone();
            }
            if let Some(sm) = req.session_mode {
                next.session_mode = Some(sm);
                if sm == ScheduleSessionMode::NewThreadEachRun {
                    next.thread_id = None;
                    next.session_dir = None;
                }
            }
            if let Some(mr) = req.max_runs {
                next.max_runs = mr.filter(|&m| m > 0);
            }
            if let Some(ref m) = req.model {
                next.model = m.clone();
            }
            if let Some(ref p) = req.profile {
                next.profile = p.clone();
            }
            if let Some(ref e) = req.executor {
                next.executor = e.clone();
            }
            if next.max_runs.is_some_and(|m| next.run_count >= m) {
                next.enabled = false;
            }
            next.next_run_at_ms = if next.enabled {
                compute_next_run_ms(&next.trigger, now_ms, next.tz_offset_secs)
            } else {
                None
            };
            if next.next_run_at_ms.is_none() {
                next.enabled = false;
            }
            next.updated_at_ms = now_ms;
            self.store.upsert_local_schedule(next);
        }
        cx.notify();
    }

    pub fn toggle_schedule_enabled_live(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(cur) = self
            .store
            .scheduled_tasks
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.enabled)
        else {
            return;
        };
        self.update_schedule_live(
            id,
            UpdateScheduleRequest {
                enabled: Some(!cur),
                ..UpdateScheduleRequest::default()
            },
            cx,
        );
    }

    pub fn delete_schedule_live(&mut self, id: String, cx: &mut Context<Self>) {
        if self.store.offline_dirty_schedule_ids.contains(&id) {
            self.store.remove_local_schedule(&id);
            cx.notify();
            return;
        }
        if let Some(gateway) = self.store.http_client.gateway_config() {
            let endpoint = gateway.base_url.trim_end_matches('/').to_owned();
            let Some(client) = self.store.http_client.for_schedule_endpoint(&endpoint) else {
                return;
            };
            self.store.schedule_mutations_in_flight.insert(id.clone());
            let rt = self.store.runtime.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let target = id.clone();
            rt.spawn(async move {
                let _ = tx.send(client.delete_schedule(&target).await);
            });
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let result = rx.await;
                let _ = weak.update(cx, |this, cx| {
                    this.store.schedule_mutations_in_flight.remove(&id);
                    match result {
                        Ok(Ok(())) => {
                            this.store.remove_local_schedule(&id);
                        }
                        Ok(Err(err)) if err.to_string().contains("404") => {
                            // Already removed on daemon; clean up local cache row.
                            this.store.remove_local_schedule(&id);
                        }
                        Ok(Err(err)) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Warning,
                                tr(locale, "Schedule deletion not confirmed", "定时任务删除未确认"),
                                Some(err.to_string()),
                            );
                        }
                        Err(_) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Warning,
                                tr(locale, "Schedule deletion not confirmed", "定时任务删除未确认"),
                                None,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
        } else {
            self.store.remove_local_schedule(&id);
            cx.notify();
        }
    }

    /// 立即手动运行指定定时任务。
    pub fn run_schedule_now_live(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(gateway) = self.store.http_client.gateway_config() {
            let endpoint = gateway.base_url.trim_end_matches('/').to_owned();
            let Some(client) = self.store.http_client.for_schedule_endpoint(&endpoint) else { return; };
            self.store.schedule_mutations_in_flight.insert(id.clone());
            let rt = self.store.runtime.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let id_clone = id.clone();
            rt.spawn(async move {
                let _ = tx.send(client.run_schedule_now(&id_clone).await);
            });
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let result = rx.await;
                let _ = weak.update(cx, |this, cx| {
                    this.store.schedule_mutations_in_flight.remove(&id);
                    match result {
                        Ok(Ok((triggered, dispatched_by))) => {
                            if !this.store.http_client.gateway_config().is_some_and(|cfg| cfg.base_url.trim_end_matches('/') == endpoint) {
                                return;
                            }
                            this.store.cache_authoritative_schedule(triggered.clone());
                            if dispatched_by == "desktop" {
                                this.dispatch_claimed_schedule(triggered, cx);
                            } else {
                                let loc = this.store.active_locale();
                                this.store.push_toast(
                                    ToastLevel::Info,
                                    tr(loc, "Triggered in qioqiod", "已由 qioqiod 后台触发"),
                                    Some(triggered.title),
                                );
                            }
                        }
                        Ok(Err(err)) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Warning,
                                tr(locale, "Schedule start not confirmed", "定时任务启动未确认"),
                                Some(err.to_string()),
                            );
                        }
                        Err(_) => {
                            let locale = this.store.active_locale();
                            this.store.push_toast(
                                ToastLevel::Warning,
                                tr(locale, "Schedule start not confirmed", "定时任务启动未确认"),
                                Some(tr(locale, "Check the daemon run history before trying again.", "请先核对后台运行记录再试，避免重复执行。").into()),
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        if let Some(task) = self.store.claim_local_schedule_now(&id, Utc::now().timestamp_millis()) {
            self.dispatch_claimed_schedule(task, cx);
        }
        cx.notify();
    }

    /// 周期调度心跳（由 `DesktopShell` 5s 轮询触发，或在测试中显式调用）：
    /// - `qioqiod` 在线：发送 `/api/schedules/client-lease` 心跳并认领活跃对话的到期任务；
    /// - `qioqiod` 离线：运行本地 SQLite 到期检查并安全派发。
    pub fn tick_schedules_live(&mut self, cx: &mut Context<Self>) {
        self.check_readme_notices_live(cx);
        if let Some(active_tid) = self.store.active_thread_id.clone() {
            self.store.sync_session_live_views_if_changed(&active_tid);
        }
        if self
            .store
            .prune_expired_auto_live_views(Utc::now().timestamp_millis())
            > 0
        {
            cx.notify();
        }
        self.probe_active_thread_live_views(false, cx);
        if let Some(gateway) = self.store.http_client.gateway_config() {
            if self.store.schedule_claim_in_flight {
                return;
            }
            let endpoint = gateway.base_url.trim_end_matches('/').to_owned();
            let thread_ids: Vec<String> = self
                .store
                .threads
                .iter()
                .filter(|t| !t.archived)
                .map(|t| t.id.clone())
                .collect();
            let project_ids: Vec<String> =
                self.store.projects.iter().map(|p| p.id.clone()).collect();
            let active_run_ids: Vec<String> = self
                .store
                .active_schedule_turns
                .values()
                .filter_map(|(_, rid)| rid.clone())
                .filter(|rid| !rid.starts_with("local-run-"))
                .collect();
            let lease_req = ClientLeaseRequest {
                client_id: self.store.desktop_client_id.clone(),
                thread_ids,
                project_ids,
                ttl_ms: 15_000,
                active_run_ids,
            };
            let Some(client) = self.store.http_client.for_schedule_endpoint(&endpoint) else { return; };
            self.store.schedule_claim_in_flight = true;
            let rt = self.store.runtime.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();
            rt.spawn(async move {
                let _ = tx.send(client.claim_client_schedules(&lease_req).await);
            });
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let response = rx.await;
                let _ = weak.update(cx, |this, cx| {
                    this.store.schedule_claim_in_flight = false;
                    if !this.store.http_client.gateway_config().is_some_and(|cfg| cfg.base_url.trim_end_matches('/') == endpoint) {
                        return;
                    }
                    this.store.schedule_daemon_confirmed = matches!(&response, Ok(Ok(_)));
                    if let Ok(Ok(resp)) = response {
                        let pending = this.store.apply_daemon_schedules_snapshot(resp.schedules, resp.recent_runs);
                        this.flush_schedule_receipts(&endpoint, cx);
                        this.sync_offline_schedules_to_daemon(pending, cx);
                        for task in resp.claimed {
                            this.dispatch_claimed_schedule(task, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        self.store.schedule_daemon_confirmed = false;
        let now_ms = Utc::now().timestamp_millis();
        let due = self.store.claim_due_local_schedules(now_ms);
        for task in due {
            self.dispatch_claimed_schedule(task, cx);
        }
    }

    /// 安全派发单条已认领的定时任务：
    /// - 严格尊重 `compaction_in_flight` 与忙会话（自动入队至 `queued_messages`，出队后真实执行并回写终态）；
    /// - 空闲时直接在目标对话内发起流式回合，**不抢占当前活动对话焦点，不永久改写线程 `work_mode`**；
    /// - 将 `turn_id -> schedule_id` 登记到 `active_schedule_turns`，在回合真正完成/出错/取消时回写终态。
    pub fn dispatch_claimed_schedule(&mut self, task: ScheduledTask, cx: &mut Context<Self>) {
        let Some(run_id) = task.active_run_id.as_deref() else { return; };
        if !run_id.starts_with("local-run-") {
            let Some(cfg) = self.store.http_client.gateway_config() else { return; };
            let endpoints = &mut self.store.schedule_run_endpoints;
            if endpoints.contains_key(run_id) {
                return;
            }
            endpoints.insert(run_id.to_owned(), cfg.base_url.trim_end_matches('/').to_owned());
        }
        if task.project_root.as_deref().is_some_and(|path| !std::path::Path::new(path).is_dir()) {
            self.report_schedule_status_live(&task.id, Some(run_id), ScheduleRunStatus::Failed, None,
                Some("Scheduled project directory is unavailable".into()), cx);
            return;
        }
        let reuse_mode = task.effective_session_mode() == ScheduleSessionMode::ReuseThread;
        if reuse_mode
            && task.thread_id.as_ref().is_some_and(|id| {
                !self
                    .store
                    .threads
                    .iter()
                    .any(|thread| thread.id == *id && !thread.archived)
            })
            || (!task.project_id.is_empty()
                && !self.store.projects.iter().any(|project| project.id == task.project_id))
        {
            self.report_schedule_status_live(&task.id, Some(run_id), ScheduleRunStatus::Failed, None,
                Some("Scheduled project or conversation is no longer available".into()), cx);
            return;
        }
        if reuse_mode
            && task.thread_id.as_ref().is_some_and(|id| {
                self.store
                    .threads
                    .iter()
                    .any(|thread| thread.id == *id && thread.is_multi_agent_room())
            })
        {
            self.report_schedule_status_live(
                &task.id,
                Some(run_id),
                ScheduleRunStatus::Failed,
                None,
                Some("Scheduled tasks cannot target multi-agent rooms yet".into()),
                cx,
            );
            return;
        }
        let locale = self.store.active_locale();
        let task_mode = schedule_to_work_mode(task.work_mode);
        let task_backend = task.executor.as_deref().and_then(AgentBackend::from_alias);
        let target_tid = if reuse_mode {
            task.thread_id
                .as_deref()
                .filter(|tid| {
                    self.store
                        .threads
                        .iter()
                        .any(|t| t.id == *tid && !t.archived && !t.is_multi_agent_room())
                })
                .map(str::to_owned)
        } else {
            None
        }
        .or_else(|| {
            if !task.project_id.is_empty() || !reuse_mode {
                let target_proj = (!task.project_id.is_empty()).then_some(task.project_id.as_str());
                Some(self.store.create_dedicated_schedule_thread(
                    None,
                    target_proj,
                    &format!("[Schedule] {}", task.title),
                    task.model.as_deref(),
                    task.profile.as_deref(),
                    task_backend,
                    task_mode,
                ))
            } else {
                self.store
                    .active_thread_id
                    .clone()
                    .filter(|tid| {
                        self.store
                            .threads
                            .iter()
                            .any(|t| t.id == *tid && !t.archived && !t.is_multi_agent_room())
                    })
                    .or_else(|| {
                        Some(self.store.create_dedicated_schedule_thread(
                            None,
                            None,
                            &format!("[Schedule] {}", task.title),
                            task.model.as_deref(),
                            task.profile.as_deref(),
                            task_backend,
                            task_mode,
                        ))
                    })
            }
        });

        let Some(tid) = target_tid else {
            self.report_schedule_status_live(
                &task.id,
                task.active_run_id.as_deref(),
                ScheduleRunStatus::Failed,
                None,
                Some("No target thread available".to_owned()),
                cx,
            );
            return;
        };

        let is_busy = self.store.compaction_in_flight.as_deref() == Some(tid.as_str())
            || self.store.is_local_session_busy(&tid)
            || self.store.threads.iter().find(|t| t.id == tid).is_some_and(|t| {
                t.status.is_active_work()
                    || matches!(
                        t.status,
                        SessionStatus::PendingApproval
                            | SessionStatus::WaitingUserInput
                            | SessionStatus::PlanReview
                    )
            });

        let prompt_text = format_scheduled_trigger_prompt(
            &task.title,
            &task.prompt,
            Utc::now().timestamp_millis(),
            task.tz_offset_secs,
        );
        if is_busy {
            let queue = self.store.queued_messages.entry(tid).or_default();
            if let Some(existing) = queue
                .iter_mut()
                .find(|m| m.schedule_id.as_deref() == Some(task.id.as_str()))
            {
                existing.text = prompt_text;
                existing.schedule_run_id = task.active_run_id.clone();
                existing.work_mode_override = Some(task_mode);
            } else {
                queue.push(QueuedMessage {
                    id: format!("q-sched-{}", &Uuid::new_v4().to_string()[..8]),
                    text: prompt_text,
                    created_at: local_hhmm_now(),
                    chips: Vec::new(),
                    schedule_id: Some(task.id.clone()),
                    schedule_run_id: task.active_run_id.clone(),
                    work_mode_override: Some(task_mode),
                });
            }
            let _ = locale;
            self.report_schedule_status_live(
                &task.id,
                task.active_run_id.as_deref(),
                ScheduleRunStatus::Queued,
                Some("Queued behind active turn".to_owned()),
                None,
                cx,
            );
            cx.notify();
            return;
        }

        let _ = locale;
        if let Some(job) = self.store.prepare_scheduled_turn_for_thread(&tid, &prompt_text) {
            self.store
                .active_schedule_turns
                .insert(job.1.clone(), (task.id.clone(), task.active_run_id.clone()));
            self.dispatch_turn_job_with_mode(job, Some(task_mode), cx);
        } else {
            self.report_schedule_status_live(
                &task.id,
                task.active_run_id.as_deref(),
                ScheduleRunStatus::Failed,
                None,
                Some("Failed preparing scheduled turn".to_owned()),
                cx,
            );
        }
        cx.notify();
    }

    /// 从忙队列中出队执行一条排队的定时任务，并衔接真实完成态追踪。
    /// Returns `true` if a turn was dispatched or a failure receipt was reported, `false` if skipped as stale.
    pub(in crate::state::app_state) fn dispatch_queued_scheduled_item(
        &mut self,
        thread_id: &str,
        item: QueuedMessage,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(sched_id) = item.schedule_id else {
            return false;
        };
        let Some(run) = item.schedule_run_id.as_deref() else {
            return false;
        };
        if !self.store.scheduled_tasks.iter().any(|task| task.id == sched_id && task.active_run_id.as_deref() == Some(run)) {
            return false;
        }
        if run.starts_with("local-run-") {
            if self.store.http_client.gateway_config().is_some() {
                return false;
            }
        } else if !self.store.http_client.gateway_config().is_some_and(|cfg| {
            self.store.schedule_run_endpoints.get(run).is_some_and(|endpoint| endpoint == cfg.base_url.trim_end_matches('/'))
        }) {
            return false;
        }
        if let Some(job) = self
            .store
            .prepare_scheduled_turn_for_thread(thread_id, &item.text)
        {
            self.store
                .active_schedule_turns
                .insert(job.1.clone(), (sched_id.clone(), item.schedule_run_id.clone()));
            self.report_schedule_status_live(
                &sched_id,
                item.schedule_run_id.as_deref(),
                ScheduleRunStatus::Running,
                Some("Dequeued and running".to_owned()),
                None,
                cx,
            );
            self.dispatch_turn_job_with_mode(job, item.work_mode_override, cx);
        } else {
            self.report_schedule_status_live(
                &sched_id,
                item.schedule_run_id.as_deref(),
                ScheduleRunStatus::Failed,
                None,
                Some("Failed starting queued scheduled turn".to_owned()),
                cx,
            );
        }
        cx.notify();
        true
    }

    /// 当定时任务驱动的对话回合真实结束/失败/取消时，回写最终执行结果并记录本地运行审计。
    pub(in crate::state::app_state) fn finish_tracked_schedule_turn(
        &mut self,
        thread_id: &str,
        turn_id: &str,
        outcome: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        let Some((schedule_id, run_id)) = self.store.active_schedule_turns.remove(turn_id) else {
            return;
        };
        if let Some(id) = run_id.as_deref() {
            self.store.save_observed_schedule_review(&schedule_id, id, thread_id, turn_id);
        }
        match outcome {
            Ok(()) => {
                let snippet = self
                    .store
                    .timelines
                    .get(thread_id)
                    .and_then(|items| {
                        items.iter().rev().find_map(|item| match item {
                            TimelineItem::AssistantTurn { id, markdown, .. } if id == turn_id => {
                                let trimmed = markdown.trim();
                                if trimmed.is_empty() {
                                    None
                                } else {
                                    Some(trimmed.chars().take(240).collect::<String>())
                                }
                            }
                            _ => None,
                        })
                    })
                    .unwrap_or_else(|| "Completed in desktop thread".to_owned());
                self.report_schedule_status_live(
                    &schedule_id,
                    run_id.as_deref(),
                    ScheduleRunStatus::Succeeded,
                    Some(snippet),
                    None,
                    cx,
                );
                self.maybe_auto_compact_schedule_thread(thread_id, &schedule_id, cx);
            }
            Err(err_msg) => {
                self.report_schedule_status_live(
                    &schedule_id,
                    run_id.as_deref(),
                    ScheduleRunStatus::Failed,
                    None,
                    Some(err_msg),
                    cx,
                );
            }
        }
    }

    pub(in crate::state::app_state) fn report_schedule_status_live(
        &mut self,
        id: &str,
        run_id: Option<&str>,
        status: ScheduleRunStatus,
        summary: Option<String>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(run_id) = run_id else { return; };
        let now_ms = Utc::now().timestamp_millis();
        let terminal = matches!(status, ScheduleRunStatus::Succeeded | ScheduleRunStatus::Failed);
        let local = run_id.starts_with("local-run-");
        if !local && terminal {
            let Some(endpoint) = self.store.schedule_run_endpoints.get(run_id).cloned() else { return; };
            let receipt = ReportScheduleRunRequest {
                status, run_id: Some(run_id.to_owned()), executor: Some("desktop".into()),
                summary, error, finished_at_ms: Some(now_ms),
            };
            if let Err(err) = self.store.db.save_schedule_receipt(&endpoint, id, run_id, &receipt) {
                let locale = self.store.active_locale();
                self.store.push_toast(ToastLevel::Warning, tr(locale, "Schedule result could not be recorded", "定时任务结果未能保存"), Some(err.to_string()));
            } else {
                self.store.schedule_run_endpoints.remove(run_id);
                self.store.schedule_receipts_waiting = self.store.db.load_schedule_receipts(&endpoint).map_or(1, |pending| pending.len());
            }
            // Reconcile against the next authoritative daemon snapshot before sending a receipt.
            cx.notify();
            return;
        }
        if !local {
            // The daemon's active run already prevents duplicate claims. Keep the
            // queued stage local; never let a late transient receipt overtake terminal status.
            if let Some(task) = self.store.scheduled_tasks.iter_mut().find(|task| task.id == id && task.active_run_id.as_deref() == Some(run_id)) {
                task.last_status = status;
            }
            cx.notify();
            return;
        }
        let before = self.store.scheduled_tasks.clone();
        let Some(task) = self.store.scheduled_tasks.iter_mut()
            .find(|task| task.id == id && task.active_run_id.as_deref() == Some(run_id)) else { return; };
        task.last_status = status;
        task.last_error = error.clone();
        task.updated_at_ms = now_ms;
        if terminal {
            task.active_run_id = None;
        }
        if self.store.persist_local_schedule_changes(before, None) && terminal
            && let Some(record) = self.store.schedule_local_recent_runs.iter_mut().find(|record| {
                record.id == run_id && record.schedule_id == id
            })
        {
            record.summary = summary;
            if status == ScheduleRunStatus::Failed {
                self.store.push_schedule_failure_notice(1);
            }
        }
        cx.notify();
    }

    fn flush_schedule_receipts(&mut self, endpoint: &str, cx: &mut Context<Self>) {
        if self.store.schedule_receipts_in_flight { return; }
        let Ok(receipts) = self.store.db.load_schedule_receipts(endpoint) else { return; };
        let mut send = Vec::new();
        let mut waiting = receipts.len();
        for (id, run, receipt) in receipts {
            if self.store.schedule_recent_runs.iter().any(|rec| {
                rec.schedule_id == id && rec.id == run && rec.finished_at_ms.is_some()
            }) {
                if self.store.db.remove_schedule_receipt(endpoint, &id, &run).is_ok() {
                    waiting = waiting.saturating_sub(1);
                }
            } else if self.store.scheduled_tasks.iter().any(|task| {
                task.id == id && task.active_run_id.as_deref() == Some(run.as_str())
            }) {
                send.push((id, run, receipt));
            } else if self.store.schedule_daemon_confirmed {
                // Schedule was deleted or daemon already moved past this run; prune stale receipt.
                if self.store.db.remove_schedule_receipt(endpoint, &id, &run).is_ok() {
                    waiting = waiting.saturating_sub(1);
                }
            }
        }
        self.store.schedule_receipts_waiting = waiting;
        if send.is_empty() { return; }
        let Some(client) = self.store.http_client.for_schedule_endpoint(endpoint) else { return; };
        self.store.schedule_receipts_in_flight = true;
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let mut acknowledged = Vec::new();
            for (id, run, receipt) in send {
                if client.report_schedule_run(&id, &receipt).await.is_ok() {
                    acknowledged.push((id, run));
                }
            }
            let _ = tx.send(acknowledged);
        });
        let weak = cx.entity().downgrade();
        let endpoint = endpoint.to_owned();
        cx.spawn(async move |_, cx| {
            let acknowledged = rx.await.unwrap_or_default();
            let _ = weak.update(cx, |this, cx| {
                this.store.schedule_receipts_in_flight = false;
                for (id, run) in acknowledged {
                    let _ = this.store.db.remove_schedule_receipt(&endpoint, &id, &run);
                }
                if this.store.http_client.gateway_config().is_some_and(|cfg| cfg.base_url.trim_end_matches('/') == endpoint)
                    && let Ok(pending) = this.store.db.load_schedule_receipts(&endpoint)
                {
                    this.store.schedule_receipts_waiting = pending.len();
                }
                cx.notify();
            });
        }).detach();
    }

    /// 处理 Composer `/schedule` 斜杠命令：
    /// - `/schedule` / `/schedule list` → 打开定时计划页
    /// - `/schedule add in 10m <prompt>`
    /// - `/schedule add every 30m <prompt>`
    /// - `/schedule add cron "0 9 * * 1-5" <prompt>`
    /// - `/schedule pause <id>` / `/schedule resume <id>` / `/schedule rm <id>` / `/schedule run <id>`
    pub fn handle_schedule_slash(&mut self, raw_arg: &str, cx: &mut Context<Self>) {
        let locale = self.store.active_locale();
        let trimmed = raw_arg.trim();
        if trimmed.eq_ignore_ascii_case("list") {
            self.store.open_schedules_page();
            self.refresh_schedules_from_daemon(cx);
            cx.notify();
            return;
        }
        if trimmed.is_empty() {
            self.store.start_schedule_creation_in_active_thread();
            cx.notify();
            return;
        }
        let (sub, rest) = trimmed
            .split_once(char::is_whitespace)
            .map(|(a, b)| (a.to_ascii_lowercase(), b.trim()))
            .unwrap_or_else(|| (trimmed.to_ascii_lowercase(), ""));
        match sub.as_str() {
            "add" => {
                let now_ms = Utc::now().timestamp_millis();
                let tz = local_tz_offset_secs();
                let parsed = parse_schedule_add_slash(rest, now_ms, tz);
                match parsed {
                    Ok((trigger, prompt)) => {
                        let title: String = prompt.chars().take(36).collect();
                        let project_id = self
                            .store
                            .active_project()
                            .map(|p| p.id.clone())
                            .unwrap_or_default();
                        let project_root = self
                            .store
                            .active_workdir()
                            .map(|p| p.display().to_string());
                        let active_model = self
                            .store
                            .active_thread()
                            .map(|t| t.model_id.clone());
                        let active_profile = self
                            .store
                            .active_thread()
                            .and_then(|t| t.scenario_id.clone());
                        let active_wm = self
                            .store
                            .active_thread()
                            .map(|t| t.work_mode)
                            .unwrap_or(WorkMode::Act);
                        let active_backend = self.store.active_agent_backend;
                        let thread_id = self
                            .store
                            .active_thread()
                            .filter(|t| !t.archived && !t.is_multi_agent_room())
                            .map(|t| t.id.clone())
                            .or_else(|| {
                                Some(self.store.create_dedicated_schedule_thread(
                                    None,
                                    (!project_id.is_empty()).then_some(project_id.as_str()),
                                    &title,
                                    active_model.as_deref(),
                                    active_profile.as_deref(),
                                    Some(active_backend),
                                    active_wm,
                                ))
                            });
                        let session_dir = thread_id
                            .as_deref()
                            .map(|tid| self.store.thread_session_dir(tid).display().to_string());
                        let work_mode = self
                            .store
                            .active_thread()
                            .map(|t| work_mode_to_schedule(t.work_mode))
                            .unwrap_or(ScheduleWorkMode::Act);
                        let active_thread = self.store.active_thread();
                        let model = active_thread
                            .map(|t| t.model_id.clone())
                            .filter(|m| !m.trim().is_empty());
                        let profile = active_thread.and_then(|t| t.scenario_id.clone());
                        let executor = self
                            .store
                            .active_agent_backend
                            .executor_flag()
                            .map(str::to_owned);
                        self.create_schedule_live(
                            CreateScheduleRequest {
                                id: None,
                                project_id,
                                project_root,
                                thread_id,
                                session_dir,
                                session_mode: Some(ScheduleSessionMode::ReuseThread),
                                title,
                                prompt,
                                trigger,
                                work_mode,
                                enabled: true,
                                tz_offset_secs: tz,
                                max_runs: None,
                                model,
                                provider: None,
                                profile,
                                executor,
                                max_retries: 0,
                                retry_backoff_secs: None,
                                webhook_url: None,
                            },
                            cx,
                        );
                    }
                    Err(err) => {
                        self.store.push_toast(
                            ToastLevel::Warning,
                            tr(locale, "Check /schedule syntax", "请检查 /schedule 语法"),
                            Some(err),
                        );
                        cx.notify();
                    }
                }
            }
            "pause" => {
                if !rest.is_empty() {
                    self.update_schedule_live(
                        rest.to_owned(),
                        UpdateScheduleRequest {
                            enabled: Some(false),
                            ..UpdateScheduleRequest::default()
                        },
                        cx,
                    );
                }
            }
            "resume" => {
                if !rest.is_empty() {
                    self.update_schedule_live(
                        rest.to_owned(),
                        UpdateScheduleRequest {
                            enabled: Some(true),
                            ..UpdateScheduleRequest::default()
                        },
                        cx,
                    );
                }
            }
            "rm" | "del" | "delete" => {
                if !rest.is_empty() {
                    self.delete_schedule_live(rest.to_owned(), cx);
                }
            }
            "run" => {
                if !rest.is_empty() {
                    self.run_schedule_now_live(rest.to_owned(), cx);
                }
            }
            "help" => {
                self.store.push_toast(
                    ToastLevel::Info,
                    tr(locale, "/schedule usage", "/schedule 用法"),
                    Some(
                        tr(
                            locale,
                            "Try: /schedule | /schedule <natural language> | /schedule add in 10m <prompt> | /schedule add every 30m <prompt> | /schedule add cron \"0 9 * * 1-5\" <prompt>",
                            "示例：/schedule | /schedule <自然语言描述> | /schedule add in 10m <提示词> | /schedule add every 30m <提示词> | /schedule add cron \"0 9 * * 1-5\" <提示词>",
                        )
                        .to_owned(),
                    ),
                );
                cx.notify();
            }
            _ => {
                self.submit_conversational_schedule_message(trimmed.to_owned(), cx);
            }
        }
    }

    /// 处理 `/todo` / `/todos` / `/task [add <text>]`。
    /// 待办状态（Pending / InProgress / Completed）与删除/清理由 Agent 管理，Desktop 不接受人工修改或删除。
    pub fn handle_task_slash(&mut self, raw_arg: &str, cx: &mut Context<Self>) {
        let trimmed = raw_arg.trim();
        let locale = self.store.active_locale();
        if trimmed.is_empty() {
            self.store.config.summary_sections.next_steps = true;
            self.store.summary_expand.next_steps_collapsed = false;
            self.store.set_summary_panel_mode(SummaryPanelMode::Expanded);
            cx.notify();
            return;
        }
        let (sub, rest) = trimmed
            .split_once(char::is_whitespace)
            .map(|(a, b)| (a.to_ascii_lowercase(), b.trim()))
            .unwrap_or_else(|| (trimmed.to_ascii_lowercase(), ""));
        match sub.as_str() {
            "add" | "+" if !rest.is_empty() => {
                self.store.add_user_task(rest);
            }
            "done" | "complete" | "check" | "toggle" | "start" | "wip" | "rm" | "remove"
            | "del" | "delete" | "clear" => {
                self.store.push_toast(
                    ToastLevel::Info,
                    tr(
                        locale,
                        "Todos are managed by the agent and cannot be modified or deleted",
                        "待办由 Agent 管理，不可在 Desktop 修改状态或删除",
                    ),
                    None,
                );
                cx.notify();
                return;
            }
            _ => {
                self.store.add_user_task(trimmed);
            }
        }
        cx.notify();
    }

    /// 处理 `/milestone [add <text> | done <n> | rm <n>]`。
    pub fn handle_milestone_slash(&mut self, raw_arg: &str, cx: &mut Context<Self>) {
        let trimmed = raw_arg.trim();
        let locale = self.store.active_locale();
        if trimmed.is_empty() {
            self.store.set_summary_panel_mode(SummaryPanelMode::Expanded);
            cx.notify();
            return;
        }
        let (sub, rest) = trimmed
            .split_once(char::is_whitespace)
            .map(|(a, b)| (a.to_ascii_lowercase(), b.trim()))
            .unwrap_or_else(|| (trimmed.to_ascii_lowercase(), ""));
        match sub.as_str() {
            "add" | "+" if !rest.is_empty() => {
                self.store.add_milestone(rest);
            }
            "done" | "next" => {
                if let Some(tid) = self.store.active_thread_id.clone()
                    && let Ok(idx) = rest.parse::<usize>()
                    && idx > 0
                    && let Some(id) = self
                        .store
                        .thread_milestones
                        .get(&tid)
                        .and_then(|v| v.get(idx - 1))
                        .map(|m| m.id.clone())
                {
                    self.store.cycle_milestone_status(&id);
                }
            }
            "rm" | "delete" => {
                if let Some(tid) = self.store.active_thread_id.clone()
                    && let Ok(idx) = rest.parse::<usize>()
                    && idx > 0
                    && let Some(id) = self
                        .store
                        .thread_milestones
                        .get(&tid)
                        .and_then(|v| v.get(idx - 1))
                        .map(|m| m.id.clone())
                {
                    self.store.remove_milestone(&id);
                }
            }
            _ => {
                self.store.add_milestone(trimmed);
            }
        }
        let _ = locale;
        cx.notify();
    }
}

/// 解析 `/schedule add <in 10m | every 30m | cron "0 9 * * 1-5"> <prompt>`。
pub(crate) fn parse_schedule_add_slash(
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
            let fields = if parts.first().is_some_and(|part| part.starts_with("CRON_TZ=")) { 6 } else { 5 };
            if parts.len() <= fields {
                return Err("Usage: /schedule add cron \"0 9 * * 1-5\" <prompt>".to_owned());
            }
            let joined_expr = parts[..fields].join(" ");
            let prompt = parts[fields..].join(" ");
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
    Err("Usage: /schedule add in 10m <prompt> | every 30m <prompt> | cron \"0 9 * * 1-5\" <prompt>".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SchedulePage {
    List,
    History,
    Editor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScheduleHistoryFilter {
    #[default]
    All,
    InProgress,
    NeedsAttention,
    Succeeded,
}

impl ScheduleHistoryFilter {
    pub(crate) fn includes(self, status: ScheduleRunStatus) -> bool {
        match self {
            Self::All => true,
            Self::InProgress => matches!(status, ScheduleRunStatus::Queued | ScheduleRunStatus::Running),
            Self::NeedsAttention => matches!(status, ScheduleRunStatus::Failed | ScheduleRunStatus::Missed),
            Self::Succeeded => status == ScheduleRunStatus::Succeeded,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ScheduleHistoryScope {
    pub(crate) id: String,
    pub(crate) title: String,
}

#[derive(Default)]
pub(crate) struct ScheduleHistoryViewState {
    pub(crate) scope: Option<ScheduleHistoryScope>,
    pub(crate) focus_run_id: Option<String>,
    pub(crate) filter: ScheduleHistoryFilter,
    pub(crate) selected: Option<String>,
    pub(crate) visible_limit: Option<usize>,
}
