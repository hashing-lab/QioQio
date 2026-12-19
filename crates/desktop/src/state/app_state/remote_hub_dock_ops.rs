//! Non-intrusive Wave 2 Right-Dock RPC mutation handlers (Git stage/commit/branch,
//! thread tasks & milestones CRUD, and `events.jsonl` session-tree rewind) for Remote Hub.

use chrono::Utc;
use gpui_kit::Context;
use qioqio_daemon::{
    DaemonError, DaemonResult, RemoteGitAction, RemoteMilestoneItem, RemoteTaskAction,
    RemoteTaskItem, RemoteThreadGitStatus,
};
use uuid::Uuid;

use crate::domain::{
    MilestoneSource, MilestoneStatus, TaskSource, TaskStepStatus, ThreadMilestone, ThreadTaskItem,
};
use crate::infra::git::{
    git_checkout_branch, git_commit_staged, git_create_and_checkout_branch, git_stage_file,
    inspect_workspace_git, validate_git_branch_name,
};
use crate::state::live_turn::rollback_thread_session_to;
use crate::state::remote_bridge::{
    build_git_status_for_dir, project_milestone_item, project_task_item,
};

use super::AppState;
use super::remote_hub_catalog::resolve_thread_workdir;

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn execute_remote_git_action(
        &mut self,
        thread_id: &str,
        action: RemoteGitAction,
        path: Option<String>,
        message: Option<String>,
        branch: Option<String>,
        stage_all_if_none: bool,
        cx: &mut Context<Self>,
    ) -> DaemonResult<RemoteThreadGitStatus> {
        let Some(workdir) = self
            .store
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| resolve_thread_workdir(&self.store, t))
        else {
            return Err(DaemonError::InvalidTarget(format!(
                "local workspace directory for thread '{thread_id}' is unavailable"
            )));
        };

        let wd_for_op = workdir.clone();
        let rt = self.store.runtime.clone();
        let res = rt
            .block_on(rt.spawn_blocking(move || -> Result<(), String> {
                match action {
                    RemoteGitAction::Refresh => Ok(()),
                    RemoteGitAction::StageFile => {
                        let p = path
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| "path is required for stage_file".to_owned())?;
                        git_stage_file(&wd_for_op, p, true)
                    }
                    RemoteGitAction::UnstageFile => {
                        let p = path
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| "path is required for unstage_file".to_owned())?;
                        git_stage_file(&wd_for_op, p, false)
                    }
                    RemoteGitAction::Commit => {
                        let msg = message
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| "commit message must not be empty".to_owned())?;
                        git_commit_staged(&wd_for_op, msg, stage_all_if_none).map(|_| ())
                    }
                    RemoteGitAction::CheckoutBranch => {
                        let b = branch
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| "branch name is required".to_owned())?;
                        git_checkout_branch(&wd_for_op, b)
                    }
                    RemoteGitAction::CreateBranch => {
                        let b = branch
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| "branch name is required".to_owned())?;
                        let valid = validate_git_branch_name(b)?;
                        git_create_and_checkout_branch(&wd_for_op, &valid).map(|_| ())
                    }
                }
            }))
            .map_err(|e| DaemonError::Backend(format!("git action task failed: {e}")))?;

        if let Err(err) = res {
            return Err(DaemonError::Backend(err));
        }

        let wd_snap = workdir.clone();
        let (snap, status) = rt
            .block_on(rt.spawn_blocking(move || {
                let snap = inspect_workspace_git(&wd_snap);
                let status = build_git_status_for_dir(&wd_snap, &snap);
                (snap, status)
            }))
            .map_err(|e| DaemonError::Backend(format!("git refresh task failed: {e}")))?;

        self.store.apply_git_snapshot(thread_id, snap);
        if let Some(ref hub) = self.store.desktop_remote_hub {
            hub.bridge.sync_from_store(&self.store);
        }
        cx.notify();
        Ok(status)
    }

    pub(super) fn execute_remote_mutate_task(
        &mut self,
        thread_id: &str,
        action: RemoteTaskAction,
        item_id: Option<String>,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) -> DaemonResult<(Vec<RemoteTaskItem>, Vec<RemoteMilestoneItem>)> {
        if !self.store.threads.iter().any(|t| t.id == thread_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        }
        let now_ms = Utc::now().timestamp_millis();
        match action {
            RemoteTaskAction::AddTask => {
                let clean = title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| DaemonError::InvalidTarget("task title required".to_owned()))?;
                let list = self.store.thread_tasks.entry(thread_id.to_owned()).or_default();
                list.push(ThreadTaskItem {
                    id: format!("task-{}", &Uuid::new_v4().to_string()[..8]),
                    thread_id: thread_id.to_owned(),
                    title: clean.chars().take(160).collect(),
                    status: TaskStepStatus::Pending,
                    source: TaskSource::User,
                    detail: String::new(),
                    updated_at_ms: now_ms,
                });
                let _ = self.store.db.replace_thread_tasks(thread_id, list);
                self.store.mirror_thread_tasks_to_session_todos(thread_id);
            }
            RemoteTaskAction::ToggleTask => {
                let id = item_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| DaemonError::InvalidTarget("item_id required".to_owned()))?;
                if let Some(list) = self.store.thread_tasks.get_mut(thread_id)
                    && let Some(item) = list.iter_mut().find(|t| t.id == id)
                {
                    item.status = item.status.next_toggle();
                    item.updated_at_ms = now_ms;
                    let _ = self.store.db.replace_thread_tasks(thread_id, list);
                    self.store.mirror_thread_tasks_to_session_todos(thread_id);
                }
            }
            RemoteTaskAction::PromoteTask => {
                let id = item_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| DaemonError::InvalidTarget("item_id required".to_owned()))?;
                if let Some(list) = self.store.thread_tasks.get_mut(thread_id)
                    && list.iter().any(|t| t.id == id)
                {
                    for item in list.iter_mut() {
                        if item.id == id {
                            item.status = TaskStepStatus::InProgress;
                            item.updated_at_ms = now_ms;
                        } else if item.status == TaskStepStatus::InProgress {
                            item.status = TaskStepStatus::Pending;
                            item.updated_at_ms = now_ms;
                        }
                    }
                    let _ = self.store.db.replace_thread_tasks(thread_id, list);
                    self.store.mirror_thread_tasks_to_session_todos(thread_id);
                }
            }
            RemoteTaskAction::RemoveTask => {
                let id = item_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| DaemonError::InvalidTarget("item_id required".to_owned()))?;
                if let Some(list) = self.store.thread_tasks.get_mut(thread_id) {
                    list.retain(|t| t.id != id);
                    let _ = self.store.db.replace_thread_tasks(thread_id, list);
                    self.store.mirror_thread_tasks_to_session_todos(thread_id);
                }
            }
            RemoteTaskAction::ClearCompletedTasks => {
                if let Some(list) = self.store.thread_tasks.get_mut(thread_id) {
                    list.retain(|t| t.status != TaskStepStatus::Completed);
                    let _ = self.store.db.replace_thread_tasks(thread_id, list);
                    self.store.mirror_thread_tasks_to_session_todos(thread_id);
                }
            }
            RemoteTaskAction::AddMilestone => {
                let clean = title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        DaemonError::InvalidTarget("milestone title required".to_owned())
                    })?;
                let list = self
                    .store
                    .thread_milestones
                    .entry(thread_id.to_owned())
                    .or_default();
                list.push(ThreadMilestone {
                    id: format!("ms-{}", &Uuid::new_v4().to_string()[..8]),
                    thread_id: thread_id.to_owned(),
                    title: clean.chars().take(160).collect(),
                    status: MilestoneStatus::Planned,
                    source: MilestoneSource::User,
                    checkpoint_git_ref: None,
                    reached_at_ms: None,
                });
                let _ = self.store.db.replace_thread_milestones(thread_id, list);
            }
            RemoteTaskAction::CycleMilestone => {
                let id = item_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| DaemonError::InvalidTarget("item_id required".to_owned()))?;
                if let Some(list) = self.store.thread_milestones.get_mut(thread_id)
                    && let Some(item) = list.iter_mut().find(|m| m.id == id)
                {
                    item.status = item.status.cycle_next();
                    item.reached_at_ms = (item.status == MilestoneStatus::Reached).then_some(now_ms);
                    let _ = self.store.db.replace_thread_milestones(thread_id, list);
                }
            }
            RemoteTaskAction::RemoveMilestone => {
                let id = item_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| DaemonError::InvalidTarget("item_id required".to_owned()))?;
                if let Some(list) = self.store.thread_milestones.get_mut(thread_id) {
                    list.retain(|m| m.id != id);
                    let _ = self.store.db.replace_thread_milestones(thread_id, list);
                }
            }
        }

        if let Some(ref hub) = self.store.desktop_remote_hub {
            hub.bridge.sync_from_store(&self.store);
        }
        cx.notify();

        let tasks = self
            .store
            .thread_tasks
            .get(thread_id)
            .map(|l| l.iter().map(project_task_item).collect())
            .unwrap_or_default();
        let milestones = self
            .store
            .thread_milestones
            .get(thread_id)
            .map(|l| l.iter().map(project_milestone_item).collect())
            .unwrap_or_default();
        Ok((tasks, milestones))
    }

    pub(super) fn execute_remote_rewind_session_event(
        &mut self,
        thread_id: &str,
        event_id: &str,
        cx: &mut Context<Self>,
    ) -> DaemonResult<()> {
        if !self.store.threads.iter().any(|t| t.id == thread_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "thread '{thread_id}' not found"
            )));
        }
        let dir = self.store.thread_session_dir(thread_id);
        rollback_thread_session_to(&self.store.runtime, &dir, event_id)
            .map_err(DaemonError::Backend)?;
        self.store.reconcile_thread_projection_from_runtime(thread_id);
        if let Some(ref hub) = self.store.desktop_remote_hub {
            hub.bridge.sync_from_store(&self.store);
        }
        cx.notify();
        Ok(())
    }
}
