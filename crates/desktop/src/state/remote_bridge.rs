//! Thread-safe bridge exposing live `qioqio-desktop` local threads, timelines, approvals, and
//! Git diffs to `qioqio_daemon::RemoteHubState` (both LAN/Tailscale direct WS and E2EE Relay).
//!
//! All mutations execute on GPUI's authoritative `AppState` entity via an async command channel,
//! preserving Desktop's single-owner SQLite persistence invariants.

#[path = "remote_bridge_cmd.rs"]
mod cmd;
#[path = "remote_bridge_impl.rs"]
mod bridge_impl;
#[path = "remote_bridge_project.rs"]
mod project;
#[path = "remote_bridge_pty.rs"]
mod pty;

pub use cmd::DesktopRemoteCommand;

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use qioqio_daemon::{
    RemoteBridgeEvent, RemoteDiffFile, RemoteHostCatalog, RemoteMilestoneItem,
    RemotePendingApprovalSummary, RemoteProjectSummary, RemoteQueuedMessage,
    RemoteRoomMemberRuntime, RemoteScheduleItem, RemoteScheduleRunItem, RemoteSettingsOverview,
    RemoteTaskItem, RemoteThreadSnapshot, RemoteThreadSummary, RemoteTimelineItem,
    default_host_catalog, fs_browse,
};
use tokio::sync::{broadcast, mpsc};

use crate::domain::{
    DEFAULT_DESKTOP_SCENARIO_ID, TaskStepStatus, WorkspaceStrategy, normalize_desktop_scenario_id,
};
use crate::state::app_state::{
    build_remote_host_catalog, local_project_roots, project_schedules_snapshot,
    project_settings_overview, resolve_thread_workdir,
};
use crate::state::{CompactionSupport, DesktopStore};

pub(crate) use project::{
    build_git_status_for_dir, project_milestone_item, project_task_item,
};
use project::{
    compute_thread_fingerprint, project_diff_file, project_queued_message, project_timeline_item,
    reasoning_effort_slug, status_slug, work_mode_slug,
};

struct BridgeSnapshotStore {
    projects: Vec<RemoteProjectSummary>,
    allowed_browse_roots: Vec<String>,
    resolved_allowed_roots: Vec<PathBuf>,
    allowed_root_strings: Vec<String>,
    thread_workdirs: HashMap<String, PathBuf>,
    thread_session_dirs: HashMap<String, PathBuf>,
    thread_tasks: HashMap<String, Vec<RemoteTaskItem>>,
    thread_milestones: HashMap<String, Vec<RemoteMilestoneItem>>,
    schedules: Vec<RemoteScheduleItem>,
    schedule_runs: Vec<RemoteScheduleRunItem>,
    settings_overview: RemoteSettingsOverview,
    catalog: RemoteHostCatalog,
    threads: Vec<RemoteThreadSummary>,
    snapshots: HashMap<String, RemoteThreadSnapshot>,
    pending_approvals: Vec<RemotePendingApprovalSummary>,
    thread_hashes: HashMap<String, u64>,
    thread_revisions: HashMap<String, u64>,
    pending_approval_counts: HashMap<String, usize>,
    list_hash: u64,
}

impl Default for BridgeSnapshotStore {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            allowed_browse_roots: Vec::new(),
            resolved_allowed_roots: Vec::new(),
            allowed_root_strings: Vec::new(),
            thread_workdirs: HashMap::new(),
            thread_session_dirs: HashMap::new(),
            thread_tasks: HashMap::new(),
            thread_milestones: HashMap::new(),
            schedules: Vec::new(),
            schedule_runs: Vec::new(),
            settings_overview: RemoteSettingsOverview::default(),
            catalog: default_host_catalog(),
            threads: Vec::new(),
            snapshots: HashMap::new(),
            pending_approvals: Vec::new(),
            thread_hashes: HashMap::new(),
            thread_revisions: HashMap::new(),
            pending_approval_counts: HashMap::new(),
            list_hash: 0,
        }
    }
}

/// Host-side bridge owned jointly by `DesktopRemoteHubHandle` and `RemoteHubState`.
pub struct DesktopRemoteBridge {
    inner: RwLock<BridgeSnapshotStore>,
    cmd_tx: mpsc::UnboundedSender<DesktopRemoteCommand>,
    events_tx: broadcast::Sender<RemoteBridgeEvent>,
    pty_registry: pty::RemotePtyRegistry,
}

impl DesktopRemoteBridge {
    #[must_use]
    pub fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<DesktopRemoteCommand>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (events_tx, _) = broadcast::channel(256);
        (
            Arc::new(Self {
                inner: RwLock::new(BridgeSnapshotStore::default()),
                cmd_tx,
                events_tx,
                pty_registry: pty::RemotePtyRegistry::new(),
            }),
            cmd_rx,
        )
    }

    /// Refreshes only the cached [`RemoteHostCatalog`] from `store` without recomputing timelines.
    pub fn sync_catalog(&self, store: &DesktopStore) {
        let next_catalog = build_remote_host_catalog(store);
        let (next_schedules, next_schedule_runs) = project_schedules_snapshot(store);
        let next_settings_overview = project_settings_overview(store);
        if let Ok(mut guard) = self.inner.write() {
            guard.catalog = next_catalog;
            guard.schedules = next_schedules;
            guard.schedule_runs = next_schedule_runs;
            guard.settings_overview = next_settings_overview;
        }
    }

    /// Returns the currently projected [`RemoteThreadSummary`] for `thread_id` synchronously.
    #[must_use]
    pub fn thread_summary_sync(&self, thread_id: &str) -> Option<RemoteThreadSummary> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.snapshots.get(thread_id).map(|s| s.thread.clone()))
    }

    /// Projects the current `DesktopStore` snapshot and broadcasts only real state deltas.
    pub fn sync_from_store(&self, store: &DesktopStore) {
        let projects: Vec<RemoteProjectSummary> = store
            .projects
            .iter()
            .filter(|p| !p.is_no_project_sentinel())
            .map(|p| RemoteProjectSummary {
                id: p.id.clone(),
                name: p.name.clone(),
                root_path: p.root_path.clone(),
                default_branch: p.default_branch.clone(),
                is_remote: p.is_remote(),
            })
            .collect();

        let configured_roots = store.config.remote_hub.allowed_browse_roots.clone();
        let proj_roots = local_project_roots(store);
        let resolved_allowed_roots =
            fs_browse::resolve_allowed_roots(&configured_roots, &proj_roots);
        let allowed_root_strings: Vec<String> = resolved_allowed_roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let next_catalog = build_remote_host_catalog(store);
        let (next_schedules, next_schedule_runs) = project_schedules_snapshot(store);
        let next_settings_overview = project_settings_overview(store);

        let project_meta: HashMap<&str, (&str, &str)> = store
            .projects
            .iter()
            .map(|p| (p.id.as_str(), (p.name.as_str(), p.default_branch.as_str())))
            .collect();

        let mut pending_events = Vec::new();
        let Ok(mut guard) = self.inner.write() else {
            return;
        };

        let mut next_threads = Vec::with_capacity(store.threads.len());
        let mut next_snapshots = HashMap::with_capacity(store.threads.len());
        let mut next_workdirs = HashMap::with_capacity(store.threads.len());
        let mut next_session_dirs = HashMap::with_capacity(store.threads.len());
        let mut next_tasks = HashMap::with_capacity(store.threads.len());
        let mut next_milestones = HashMap::with_capacity(store.threads.len());
        let mut next_pending_approvals = Vec::new();

        for thread in &store.threads {
            if let Some(wd) = resolve_thread_workdir(store, thread) {
                next_workdirs.insert(thread.id.clone(), wd);
            }
            next_session_dirs.insert(thread.id.clone(), store.thread_session_dir(&thread.id));
            if let Some(tasks) = store.thread_tasks.get(&thread.id) {
                next_tasks.insert(
                    thread.id.clone(),
                    tasks.iter().map(project_task_item).collect(),
                );
            }
            if let Some(ms) = store.thread_milestones.get(&thread.id) {
                next_milestones.insert(
                    thread.id.clone(),
                    ms.iter().map(project_milestone_item).collect(),
                );
            }
            let timeline_raw = store.timelines.get(&thread.id).map(Vec::as_slice).unwrap_or(&[]);
            let diffs_raw = store.diffs.get(&thread.id).map(Vec::as_slice).unwrap_or(&[]);
            let queued_messages: Vec<RemoteQueuedMessage> = store
                .queued_messages
                .get(&thread.id)
                .map(|q| q.iter().map(project_queued_message).collect())
                .unwrap_or_default();
            let next_suggestion = store
                .composer_next_suggestions
                .get(&thread.id)
                .filter(|s| !s.dismissed && !s.text.trim().is_empty())
                .map(|s| s.text.clone());

            let timeline: Vec<RemoteTimelineItem> = timeline_raw
                .iter()
                .filter_map(|item| project_timeline_item(store, item))
                .collect();
            let diffs: Vec<RemoteDiffFile> = diffs_raw.iter().map(project_diff_file).collect();
            let mut pending_approval_count = 0usize;
            for item in &timeline {
                match item {
                    RemoteTimelineItem::ApprovalCard {
                        id,
                        high_risk,
                        tool_name,
                        target,
                        reason,
                        supports_session,
                        resolution: None,
                        ..
                    } => {
                        pending_approval_count += 1;
                        if !thread.archived {
                            next_pending_approvals.push(RemotePendingApprovalSummary {
                                thread_id: thread.id.clone(),
                                thread_title: thread.title.clone(),
                                card_id: id.clone(),
                                high_risk: *high_risk,
                                tool_name: tool_name.clone(),
                                target: target.clone(),
                                reason: reason.clone(),
                                supports_session: *supports_session,
                            });
                        }
                    }
                    RemoteTimelineItem::AskUserCard {
                        id,
                        question,
                        submitted: false,
                        ..
                    } => {
                        pending_approval_count += 1;
                        if !thread.archived {
                            next_pending_approvals.push(RemotePendingApprovalSummary {
                                thread_id: thread.id.clone(),
                                thread_title: thread.title.clone(),
                                card_id: id.clone(),
                                high_risk: false,
                                tool_name: "ask_user".to_owned(),
                                target: String::new(),
                                reason: question.clone(),
                                supports_session: false,
                            });
                        }
                    }
                    _ => {}
                }
            }
            let is_streaming = timeline.iter().any(|item| {
                matches!(
                    item,
                    RemoteTimelineItem::AssistantTurn {
                        is_streaming: true,
                        ..
                    }
                )
            }) || thread.status.is_active_work();

            let (project_name, project_branch) = project_meta
                .get(thread.project_id.as_str())
                .copied()
                .unwrap_or(("No Project", "main"));
            let scenario = normalize_desktop_scenario_id(
                thread
                    .scenario_id
                    .as_deref()
                    .unwrap_or(DEFAULT_DESKTOP_SCENARIO_ID),
            );
            let (workspace_strategy, worktree_branch) = match &thread.workspace_strategy {
                WorkspaceStrategy::Local => ("local".to_owned(), None),
                WorkspaceStrategy::Worktree { branch, .. } => {
                    ("worktree".to_owned(), Some(branch.clone()))
                }
            };
            let compaction_cap = store.compaction_capability_for_thread(&thread.id);
            let compaction_supported = compaction_cap.support == CompactionSupport::Supported;
            let compaction_in_flight =
                store.compaction_in_flight.as_deref() == Some(thread.id.as_str());
            let (task_done, task_total) = store
                .thread_tasks
                .get(&thread.id)
                .map(|tasks| {
                    let done = tasks
                        .iter()
                        .filter(|t| t.status == TaskStepStatus::Completed)
                        .count();
                    (done, tasks.len())
                })
                .unwrap_or((0, 0));

            let room_members: Vec<qioqio_daemon::local_session::RoomMemberSpec> =
                store.room_wire_specs(&thread.id);
            let default_target_member_id = thread
                .room_config
                .as_ref()
                .and_then(|c| c.default_target_member_id.clone());
            let task_worktrees = thread
                .room_config
                .as_ref()
                .map(|c| c.task_worktrees.clone())
                .unwrap_or_default();
            let member_runtime: Vec<RemoteRoomMemberRuntime> = thread
                .room_participants()
                .iter()
                .map(|p| {
                    let view = store.room_member_view(&thread.id, &p.id);
                    let state = view
                        .map(|v| format!("{:?}", v.state).to_ascii_lowercase())
                        .unwrap_or_else(|| "idle".to_owned());
                    RemoteRoomMemberRuntime {
                        member_id: p.id.clone(),
                        state,
                        active_tool: view.and_then(|v| v.active_tool.clone()),
                        active_turn_id: view.and_then(|v| v.active_turn_id.clone()),
                    }
                })
                .collect();
            let mut hash = compute_thread_fingerprint(
                thread,
                &scenario,
                &timeline,
                &diffs,
                &queued_messages,
                next_suggestion.as_deref(),
            );
            if !room_members.is_empty() {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                hash.hash(&mut h);
                default_target_member_id.hash(&mut h);
                for m in &room_members {
                    m.id.hash(&mut h);
                    m.handle.hash(&mut h);
                    m.display_name.hash(&mut h);
                    m.executor.hash(&mut h);
                    m.provider.hash(&mut h);
                    m.model_id.hash(&mut h);
                    m.context_window.hash(&mut h);
                    m.effort.hash(&mut h);
                    m.role_prompt.hash(&mut h);
                    m.is_lead.hash(&mut h);
                    m.read_only.hash(&mut h);
                }
                for wt in &task_worktrees {
                    wt.task_id.hash(&mut h);
                    wt.branch.hash(&mut h);
                    wt.path.hash(&mut h);
                }
                for rt in &member_runtime {
                    rt.member_id.hash(&mut h);
                    rt.state.hash(&mut h);
                    rt.active_tool.hash(&mut h);
                    rt.active_turn_id.hash(&mut h);
                }
                hash = h.finish();
            }
            let changed = guard.thread_hashes.get(&thread.id).copied() != Some(hash);
            let rev = if changed {
                let next_rev = guard
                    .thread_revisions
                    .get(&thread.id)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(1);
                guard.thread_revisions.insert(thread.id.clone(), next_rev);
                guard.thread_hashes.insert(thread.id.clone(), hash);
                let prev_approvals = guard
                    .pending_approval_counts
                    .insert(thread.id.clone(), pending_approval_count)
                    .unwrap_or(0);
                pending_events.push(RemoteBridgeEvent::ThreadUpdated {
                    thread_id: thread.id.clone(),
                    revision: next_rev,
                    has_pending_approval: pending_approval_count > prev_approvals,
                });
                next_rev
            } else {
                guard.thread_revisions.get(&thread.id).copied().unwrap_or(1)
            };

            let summary = RemoteThreadSummary {
                id: thread.id.clone(),
                project_id: thread.project_id.clone(),
                project_name: project_name.to_owned(),
                title: thread.title.clone(),
                status: status_slug(thread.status).to_owned(),
                model_id: thread.model_id.clone(),
                agent_backend: thread.agent_backend.display_name().to_owned(),
                work_mode: work_mode_slug(thread.work_mode).to_owned(),
                updated_at: thread.updated_at.clone(),
                last_activity_ms: thread.last_activity_ms,
                pending_approval_count,
                diff_added: thread.diff_added,
                diff_removed: thread.diff_removed,
                is_streaming,
                revision: rev,
                scenario,
                pinned: thread.pinned,
                archived: thread.archived,
                unread: thread.unread,
                reasoning_effort: reasoning_effort_slug(thread.reasoning_effort).to_owned(),
                workspace_strategy,
                worktree_branch,
                project_branch: project_branch.to_owned(),
                context_used_tokens: thread.context_used_tokens,
                context_limit_tokens: thread.context_limit_tokens,
                last_input_tokens: thread.last_input_tokens,
                active_context_tokens_est: thread.active_context_tokens_est,
                compaction_supported,
                compaction_in_flight,
                queued_count: queued_messages.len(),
                task_done,
                task_total,
                participant_count: room_members.len(),
            };

            next_snapshots.insert(
                thread.id.clone(),
                RemoteThreadSnapshot {
                    thread: summary.clone(),
                    timeline,
                    diffs,
                    queued_messages,
                    next_suggestion,
                    room_members,
                    default_target_member_id,
                    task_worktrees,
                    member_runtime,
                },
            );
            next_threads.push(summary);
        }

        next_threads.sort_by(|a, b| {
            a.archived
                .cmp(&b.archived)
                .then_with(|| b.pinned.cmp(&a.pinned))
                .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
        });

        let mut list_hasher = std::collections::hash_map::DefaultHasher::new();
        for t in &next_threads {
            t.id.hash(&mut list_hasher);
            t.title.hash(&mut list_hasher);
            t.pinned.hash(&mut list_hasher);
            t.archived.hash(&mut list_hasher);
            t.unread.hash(&mut list_hasher);
            t.status.hash(&mut list_hasher);
            t.model_id.hash(&mut list_hasher);
            t.agent_backend.hash(&mut list_hasher);
            t.work_mode.hash(&mut list_hasher);
            t.reasoning_effort.hash(&mut list_hasher);
            t.scenario.hash(&mut list_hasher);
            t.pending_approval_count.hash(&mut list_hasher);
            t.is_streaming.hash(&mut list_hasher);
            t.queued_count.hash(&mut list_hasher);
            t.diff_added.hash(&mut list_hasher);
            t.diff_removed.hash(&mut list_hasher);
            t.participant_count.hash(&mut list_hasher);
        }
        let next_list_hash = list_hasher.finish();
        if next_list_hash != guard.list_hash && pending_events.is_empty() {
            pending_events.push(RemoteBridgeEvent::ThreadsListChanged);
        }
        guard.list_hash = next_list_hash;
        guard.projects = projects;
        guard.allowed_browse_roots = configured_roots;
        guard.resolved_allowed_roots = resolved_allowed_roots;
        guard.allowed_root_strings = allowed_root_strings;
        guard.thread_workdirs = next_workdirs;
        guard.thread_session_dirs = next_session_dirs;
        guard.thread_tasks = next_tasks;
        guard.thread_milestones = next_milestones;
        guard.schedules = next_schedules;
        guard.schedule_runs = next_schedule_runs;
        guard.settings_overview = next_settings_overview;
        guard.catalog = next_catalog;
        guard
            .thread_hashes
            .retain(|id, _| next_snapshots.contains_key(id));
        guard
            .thread_revisions
            .retain(|id, _| next_snapshots.contains_key(id));
        guard
            .pending_approval_counts
            .retain(|id, _| next_snapshots.contains_key(id));
        guard.threads = next_threads;
        guard.snapshots = next_snapshots;
        guard.pending_approvals = next_pending_approvals;
        drop(guard);

        for ev in pending_events {
            let _ = self.events_tx.send(ev);
        }
    }
}

#[cfg(test)]
#[path = "remote_bridge_tests.rs"]
mod tests;
