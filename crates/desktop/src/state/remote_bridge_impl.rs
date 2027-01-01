//! `RemoteWorkspaceBridge` async trait implementation for [`DesktopRemoteBridge`].

use qioqio_daemon::{
    DaemonError, DaemonResult, HostDirListing, RemoteApprovalDecision, RemoteBlackboardEntry,
    RemoteBridgeEvent, RemoteContextChip, RemoteCreateThreadRequest, RemoteGitAction,
    RemoteHostCatalog, RemoteMilestoneItem, RemotePendingApprovalSummary, RemoteProjectSummary,
    RemoteQueueAction, RemoteScheduleAction, RemoteScheduleItem, RemoteScheduleRunItem,
    RemoteSearchKind, RemoteSessionEventNode, RemoteSettingsOverview, RemoteTaskAction,
    RemoteTaskItem, RemoteThreadFileContent, RemoteThreadFileEntry, RemoteThreadGitStatus,
    RemoteThreadMetaUpdate, RemoteThreadSnapshot, RemoteThreadSummary, RemoteUpsertScheduleRequest,
    RemoteWorkspaceBridge, RemoteWorkspaceEntry, default_host_catalog, fs_browse, fs_thread,
};
use tokio::sync::{broadcast, oneshot};

use crate::infra::config::DesktopConfig;
use crate::infra::git::inspect_workspace_git;
use crate::state::live_turn::{load_thread_session_events, load_workspace_blackboard_entries};

use super::project::{
    build_git_status_for_dir, project_blackboard_entry, project_session_event_node,
};
use super::{DesktopRemoteBridge, DesktopRemoteCommand};

#[qioqio_daemon::async_trait]
impl RemoteWorkspaceBridge for DesktopRemoteBridge {
    async fn list_projects(&self) -> Vec<RemoteProjectSummary> {
        self.inner
            .read()
            .map(|g| g.projects.clone())
            .unwrap_or_default()
    }

    async fn list_threads(&self) -> Vec<RemoteThreadSummary> {
        self.inner
            .read()
            .map(|g| g.threads.clone())
            .unwrap_or_default()
    }

    async fn get_thread_snapshot(&self, thread_id: &str) -> Option<RemoteThreadSnapshot> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.snapshots.get(thread_id).cloned())
    }

    async fn list_pending_approvals(&self) -> Vec<RemotePendingApprovalSummary> {
        self.inner
            .read()
            .map(|g| g.pending_approvals.clone())
            .unwrap_or_default()
    }

    async fn create_thread(
        &self,
        req: RemoteCreateThreadRequest,
    ) -> DaemonResult<RemoteThreadSummary> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::CreateThread { req, reply: tx })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn send_prompt(&self, thread_id: &str, prompt: String) -> DaemonResult<()> {
        self.send_prompt_with_chips(thread_id, prompt, Vec::new())
            .await
    }

    async fn send_prompt_with_chips(
        &self,
        thread_id: &str,
        prompt: String,
        chips: Vec<RemoteContextChip>,
    ) -> DaemonResult<()> {
        self.send_prompt_with_targets(thread_id, prompt, chips, Vec::new())
            .await
    }

    async fn send_prompt_with_targets(
        &self,
        thread_id: &str,
        prompt: String,
        chips: Vec<RemoteContextChip>,
        target_member_ids: Vec<String>,
    ) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::SendPrompt {
                thread_id: thread_id.to_owned(),
                prompt,
                chips,
                target_member_ids,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn resolve_approval(
        &self,
        thread_id: &str,
        card_id: &str,
        decision: RemoteApprovalDecision,
    ) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::ResolveApproval {
                thread_id: thread_id.to_owned(),
                card_id: card_id.to_owned(),
                decision,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn answer_question(
        &self,
        thread_id: &str,
        card_id: &str,
        selected_ids: Vec<String>,
        custom_note: String,
    ) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::AnswerQuestion {
                thread_id: thread_id.to_owned(),
                card_id: card_id.to_owned(),
                selected_ids,
                custom_note,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn cancel_turn(&self, thread_id: &str) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::CancelTurn {
                thread_id: thread_id.to_owned(),
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn compact_thread(&self, thread_id: &str) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::CompactThread {
                thread_id: thread_id.to_owned(),
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn list_workspaces(&self) -> (Vec<RemoteProjectSummary>, Vec<String>) {
        self.inner
            .read()
            .map(|g| (g.projects.clone(), g.allowed_root_strings.clone()))
            .unwrap_or_default()
    }

    async fn browse_host_dir(&self, path: Option<String>) -> DaemonResult<HostDirListing> {
        let roots = self
            .inner
            .read()
            .map(|g| g.resolved_allowed_roots.clone())
            .unwrap_or_default();
        tokio::task::spawn_blocking(move || fs_browse::browse_host_dir(path.as_deref(), &roots))
            .await
            .map_err(|err| DaemonError::Backend(format!("browse task failed: {err}")))?
    }

    async fn search_workspace_entries(
        &self,
        thread_id: &str,
        query: &str,
        kind: RemoteSearchKind,
        limit: usize,
    ) -> DaemonResult<Vec<RemoteWorkspaceEntry>> {
        let workdir = self
            .inner
            .read()
            .ok()
            .and_then(|g| g.thread_workdirs.get(thread_id).cloned())
            .ok_or_else(|| {
                DaemonError::InvalidTarget(format!(
                    "local workspace directory for thread '{thread_id}' is unavailable"
                ))
            })?;
        let query_owned = query.to_owned();
        let qioqio_home = Some(DesktopConfig::qioqio_home_dir());
        tokio::task::spawn_blocking(move || {
            fs_browse::search_workspace_entries(
                &workdir,
                &query_owned,
                kind,
                limit,
                qioqio_home.as_deref(),
            )
        })
        .await
        .map_err(|err| DaemonError::Backend(format!("workspace search task failed: {err}")))?
    }

    async fn get_host_catalog(&self) -> RemoteHostCatalog {
        self.inner
            .read()
            .map(|g| g.catalog.clone())
            .unwrap_or_else(|_| default_host_catalog())
    }

    async fn set_thread_config(
        &self,
        thread_id: &str,
        scenario: Option<String>,
        work_mode: Option<String>,
        model_id: Option<String>,
        agent_backend: Option<String>,
        reasoning_effort: Option<String>,
    ) -> DaemonResult<RemoteThreadSummary> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::SetThreadConfig {
                thread_id: thread_id.to_owned(),
                scenario,
                work_mode,
                model_id,
                agent_backend,
                reasoning_effort,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn update_thread_meta(
        &self,
        thread_id: &str,
        update: RemoteThreadMetaUpdate,
    ) -> DaemonResult<RemoteThreadSummary> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::UpdateThreadMeta {
                thread_id: thread_id.to_owned(),
                update,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn delete_thread(&self, thread_id: &str) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::DeleteThread {
                thread_id: thread_id.to_owned(),
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn manage_queue(
        &self,
        thread_id: &str,
        action: RemoteQueueAction,
        msg_id: Option<String>,
    ) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::ManageQueue {
                thread_id: thread_id.to_owned(),
                action,
                msg_id,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn dismiss_error_banner(&self, thread_id: &str, banner_id: &str) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::DismissErrorBanner {
                thread_id: thread_id.to_owned(),
                banner_id: banner_id.to_owned(),
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn resolve_plan(
        &self,
        thread_id: &str,
        card_id: &str,
        approve: bool,
    ) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::ResolvePlan {
                thread_id: thread_id.to_owned(),
                card_id: card_id.to_owned(),
                approve,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn rewind_thread(
        &self,
        thread_id: &str,
        target_message_id: &str,
        revert_files: bool,
    ) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::RewindThread {
                thread_id: thread_id.to_owned(),
                target_message_id: target_message_id.to_owned(),
                revert_files,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn list_thread_files(
        &self,
        thread_id: &str,
        rel_dir: Option<String>,
    ) -> DaemonResult<(String, Vec<RemoteThreadFileEntry>)> {
        let workdir = self
            .inner
            .read()
            .ok()
            .and_then(|g| g.thread_workdirs.get(thread_id).cloned())
            .ok_or_else(|| {
                DaemonError::InvalidTarget(format!(
                    "local workspace directory for thread '{thread_id}' is unavailable"
                ))
            })?;
        tokio::task::spawn_blocking(move || {
            fs_thread::list_thread_files_sandboxed(&workdir, rel_dir.as_deref())
        })
        .await
        .map_err(|e| DaemonError::Backend(format!("list files task failed: {e}")))?
    }

    async fn read_thread_file(
        &self,
        thread_id: &str,
        rel_path: &str,
    ) -> DaemonResult<RemoteThreadFileContent> {
        let workdir = self
            .inner
            .read()
            .ok()
            .and_then(|g| g.thread_workdirs.get(thread_id).cloned())
            .ok_or_else(|| {
                DaemonError::InvalidTarget(format!(
                    "local workspace directory for thread '{thread_id}' is unavailable"
                ))
            })?;
        let path_owned = rel_path.to_owned();
        tokio::task::spawn_blocking(move || {
            fs_thread::read_thread_file_sandboxed(&workdir, &path_owned, None)
        })
        .await
        .map_err(|e| DaemonError::Backend(format!("read file task failed: {e}")))?
    }

    async fn get_thread_git_status(&self, thread_id: &str) -> DaemonResult<RemoteThreadGitStatus> {
        let workdir = self
            .inner
            .read()
            .ok()
            .and_then(|g| g.thread_workdirs.get(thread_id).cloned())
            .ok_or_else(|| {
                DaemonError::InvalidTarget(format!(
                    "local workspace directory for thread '{thread_id}' is unavailable"
                ))
            })?;
        tokio::task::spawn_blocking(move || {
            let snap = inspect_workspace_git(&workdir);
            build_git_status_for_dir(&workdir, &snap)
        })
        .await
        .map_err(|e| DaemonError::Backend(format!("git status task failed: {e}")))
    }

    async fn git_thread_action(
        &self,
        thread_id: &str,
        action: RemoteGitAction,
        path: Option<String>,
        message: Option<String>,
        branch: Option<String>,
        stage_all_if_none: bool,
    ) -> DaemonResult<RemoteThreadGitStatus> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::GitThreadAction {
                thread_id: thread_id.to_owned(),
                action,
                path,
                message,
                branch,
                stage_all_if_none,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn get_thread_blackboard(
        &self,
        thread_id: &str,
    ) -> DaemonResult<Vec<RemoteBlackboardEntry>> {
        let (workdir, session_dir) = self
            .inner
            .read()
            .ok()
            .map(|g| {
                (
                    g.thread_workdirs.get(thread_id).cloned(),
                    g.thread_session_dirs.get(thread_id).cloned(),
                )
            })
            .unwrap_or((None, None));
        tokio::task::spawn_blocking(move || {
            load_workspace_blackboard_entries(workdir.as_deref(), session_dir.as_deref())
                .iter()
                .map(project_blackboard_entry)
                .collect()
        })
        .await
        .map_err(|e| DaemonError::Backend(format!("blackboard task failed: {e}")))
    }

    async fn get_thread_tasks(
        &self,
        thread_id: &str,
    ) -> DaemonResult<(Vec<RemoteTaskItem>, Vec<RemoteMilestoneItem>)> {
        let guard = self
            .inner
            .read()
            .map_err(|_| DaemonError::Backend("bridge lock poisoned".to_owned()))?;
        let tasks = guard.thread_tasks.get(thread_id).cloned().unwrap_or_default();
        let milestones = guard
            .thread_milestones
            .get(thread_id)
            .cloned()
            .unwrap_or_default();
        Ok((tasks, milestones))
    }

    async fn mutate_thread_task(
        &self,
        thread_id: &str,
        action: RemoteTaskAction,
        item_id: Option<String>,
        title: Option<String>,
    ) -> DaemonResult<(Vec<RemoteTaskItem>, Vec<RemoteMilestoneItem>)> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::MutateThreadTask {
                thread_id: thread_id.to_owned(),
                action,
                item_id,
                title,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn get_thread_session_tree(
        &self,
        thread_id: &str,
    ) -> DaemonResult<Vec<RemoteSessionEventNode>> {
        let (is_room, session_dir) = self
            .inner
            .read()
            .ok()
            .map(|g| {
                let is_room = g
                    .snapshots
                    .get(thread_id)
                    .is_some_and(|s| !s.room_members.is_empty());
                (is_room, g.thread_session_dirs.get(thread_id).cloned())
            })
            .unwrap_or((false, None));
        if is_room {
            // Multi-agent rooms use `room_feed.jsonl` and per-member logs rather than a single
            // root `events.jsonl` tree; never surface stale pre-promotion root events.
            return Ok(Vec::new());
        }
        let Some(dir) = session_dir else {
            return Ok(Vec::new());
        };
        tokio::task::spawn_blocking(move || {
            load_thread_session_events(&dir)
                .iter()
                .map(project_session_event_node)
                .collect()
        })
        .await
        .map_err(|e| DaemonError::Backend(format!("session tree task failed: {e}")))
    }

    async fn rewind_session_event(&self, thread_id: &str, event_id: &str) -> DaemonResult<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::RewindSessionEvent {
                thread_id: thread_id.to_owned(),
                event_id: event_id.to_owned(),
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn list_schedules(&self) -> (Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>) {
        self.inner
            .read()
            .map(|g| (g.schedules.clone(), g.schedule_runs.clone()))
            .unwrap_or_default()
    }

    async fn upsert_schedule(
        &self,
        schedule: RemoteUpsertScheduleRequest,
    ) -> DaemonResult<(Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>)> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::UpsertSchedule {
                schedule,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn schedule_action(
        &self,
        schedule_id: &str,
        action: RemoteScheduleAction,
    ) -> DaemonResult<(Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>)> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::ScheduleAction {
                schedule_id: schedule_id.to_owned(),
                action,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn get_settings_overview(&self) -> RemoteSettingsOverview {
        self.inner
            .read()
            .map(|g| g.settings_overview.clone())
            .unwrap_or_default()
    }

    async fn toggle_module(
        &self,
        module_id: &str,
        scope: Option<String>,
        project_id: Option<String>,
        thread_id: Option<String>,
    ) -> DaemonResult<RemoteSettingsOverview> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::ToggleModule {
                module_id: module_id.to_owned(),
                scope,
                project_id,
                thread_id,
                reply: tx,
            })
            .map_err(|_| DaemonError::Backend("desktop UI closed".to_owned()))?;
        rx.await
            .map_err(|_| DaemonError::Backend("desktop command dropped".to_owned()))?
    }

    async fn terminal_open(
        &self,
        thread_id: &str,
        cols: u16,
        rows: u16,
    ) -> DaemonResult<(String, String, String)> {
        let workdir = self
            .inner
            .read()
            .ok()
            .and_then(|g| g.thread_workdirs.get(thread_id).cloned())
            .ok_or_else(|| {
                DaemonError::InvalidTarget(format!(
                    "local workspace directory for thread '{thread_id}' is unavailable"
                ))
            })?;
        self.pty_registry
            .open(workdir, cols, rows, self.events_tx.clone())
    }

    async fn terminal_input(&self, terminal_id: &str, data: &str) -> DaemonResult<()> {
        self.pty_registry.send_input(terminal_id, data)
    }

    async fn terminal_resize(
        &self,
        terminal_id: &str,
        cols: u16,
        rows: u16,
    ) -> DaemonResult<()> {
        self.pty_registry.resize(terminal_id, cols, rows)
    }

    async fn terminal_close(&self, terminal_id: &str) -> DaemonResult<()> {
        self.pty_registry.close(terminal_id);
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent> {
        self.events_tx.subscribe()
    }
}
