//! Thread-safe bridge exposing live `qioqio-desktop` local threads, timelines, approvals, and
//! Git diffs to `qioqio_daemon::RemoteHubState` (both LAN/Tailscale direct WS and E2EE Relay).
//!
//! All mutations execute on GPUI's authoritative `AppState` entity via an async command channel,
//! preserving Desktop's single-owner SQLite persistence invariants.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use qioqio_daemon::{
    DaemonError, DaemonResult, HostDirListing, RemoteApprovalDecision, RemoteBridgeEvent,
    RemoteCreateThreadRequest, RemoteDiffFile, RemoteDiffHunk, RemoteDiffLine, RemoteHostCatalog,
    RemoteProjectSummary, RemoteQuestionOption, RemoteSearchKind, RemoteThreadSnapshot,
    RemoteThreadSummary, RemoteTimelineItem, RemoteWorkLogEntry, RemoteWorkspaceBridge,
    RemoteWorkspaceEntry, default_host_catalog, fs_browse,
};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::domain::{
    ApprovalTier, DEFAULT_DESKTOP_SCENARIO_ID, DiffFile, DiffLineKind, SessionStatus, Thread,
    TimelineItem, WorkMode, normalize_desktop_scenario_id,
};
use crate::infra::config::DesktopConfig;
use crate::state::DesktopStore;
use crate::state::app_state::{
    build_remote_host_catalog, local_project_roots, resolve_thread_workdir,
};

/// Command dispatched from a remote Mobile/Browser client into Desktop's GPUI `AppState`.
pub enum DesktopRemoteCommand {
    CreateThread {
        req: RemoteCreateThreadRequest,
        reply: oneshot::Sender<DaemonResult<RemoteThreadSummary>>,
    },
    SetThreadConfig {
        thread_id: String,
        scenario: Option<String>,
        work_mode: Option<String>,
        model_id: Option<String>,
        agent_backend: Option<String>,
        reply: oneshot::Sender<DaemonResult<RemoteThreadSummary>>,
    },
    SendPrompt {
        thread_id: String,
        prompt: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    ResolveApproval {
        thread_id: String,
        card_id: String,
        decision: RemoteApprovalDecision,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    AnswerQuestion {
        thread_id: String,
        card_id: String,
        selected_ids: Vec<String>,
        custom_note: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    ResolvePlan {
        thread_id: String,
        card_id: String,
        approve: bool,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    RewindThread {
        thread_id: String,
        target_message_id: String,
        revert_files: bool,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    CancelTurn {
        thread_id: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
    CompactThread {
        thread_id: String,
        reply: oneshot::Sender<DaemonResult<()>>,
    },
}

struct BridgeSnapshotStore {
    projects: Vec<RemoteProjectSummary>,
    allowed_browse_roots: Vec<String>,
    resolved_allowed_roots: Vec<PathBuf>,
    allowed_root_strings: Vec<String>,
    thread_workdirs: HashMap<String, PathBuf>,
    catalog: RemoteHostCatalog,
    threads: Vec<RemoteThreadSummary>,
    snapshots: HashMap<String, RemoteThreadSnapshot>,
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
            catalog: default_host_catalog(),
            threads: Vec::new(),
            snapshots: HashMap::new(),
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
}

impl DesktopRemoteBridge {
    #[must_use]
    pub fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<DesktopRemoteCommand>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (events_tx, _) = broadcast::channel(128);
        (
            Arc::new(Self {
                inner: RwLock::new(BridgeSnapshotStore::default()),
                cmd_tx,
                events_tx,
            }),
            cmd_rx,
        )
    }

    /// Refreshes only the cached [`RemoteHostCatalog`] from `store` without recomputing timelines.
    pub fn sync_catalog(&self, store: &DesktopStore) {
        let next_catalog = build_remote_host_catalog(store);
        if let Ok(mut guard) = self.inner.write() {
            guard.catalog = next_catalog;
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

        let project_names: HashMap<&str, &str> = store
            .projects
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str()))
            .collect();

        let mut pending_events = Vec::new();
        let Ok(mut guard) = self.inner.write() else {
            return;
        };

        let mut next_threads = Vec::with_capacity(store.threads.len());
        let mut next_snapshots = HashMap::with_capacity(store.threads.len());
        let mut next_workdirs = HashMap::with_capacity(store.threads.len());

        for thread in store.threads.iter().filter(|t| !t.archived) {
            if let Some(wd) = resolve_thread_workdir(store, thread) {
                next_workdirs.insert(thread.id.clone(), wd);
            }
            let timeline_raw = store.timelines.get(&thread.id).map(Vec::as_slice).unwrap_or(&[]);
            let diffs_raw = store.diffs.get(&thread.id).map(Vec::as_slice).unwrap_or(&[]);

            let timeline: Vec<RemoteTimelineItem> = timeline_raw
                .iter()
                .filter_map(|item| project_timeline_item(store, item))
                .collect();
            let diffs: Vec<RemoteDiffFile> = diffs_raw.iter().map(project_diff_file).collect();
            let pending_approval_count = timeline
                .iter()
                .filter(|item| {
                    matches!(
                        item,
                        RemoteTimelineItem::ApprovalCard {
                            resolution: None,
                            ..
                        } | RemoteTimelineItem::AskUserCard {
                            submitted: false,
                            ..
                        }
                    )
                })
                .count();
            let is_streaming = timeline.iter().any(|item| {
                matches!(
                    item,
                    RemoteTimelineItem::AssistantTurn {
                        is_streaming: true,
                        ..
                    }
                )
            }) || thread.status.is_active_work();

            let project_name = project_names
                .get(thread.project_id.as_str())
                .copied()
                .unwrap_or("No Project")
                .to_owned();
            let scenario = normalize_desktop_scenario_id(
                thread
                    .scenario_id
                    .as_deref()
                    .unwrap_or(DEFAULT_DESKTOP_SCENARIO_ID),
            );

            let hash = compute_thread_fingerprint(thread, &scenario, &timeline, &diffs);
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
                project_name,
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
            };

            next_snapshots.insert(
                thread.id.clone(),
                RemoteThreadSnapshot {
                    thread: summary.clone(),
                    timeline,
                    diffs,
                },
            );
            next_threads.push(summary);
        }

        next_threads.sort_by_key(|a| std::cmp::Reverse(a.last_activity_ms));

        let mut list_hasher = std::collections::hash_map::DefaultHasher::new();
        for t in &next_threads {
            t.id.hash(&mut list_hasher);
            t.title.hash(&mut list_hasher);
            t.status.hash(&mut list_hasher);
            t.model_id.hash(&mut list_hasher);
            t.agent_backend.hash(&mut list_hasher);
            t.work_mode.hash(&mut list_hasher);
            t.scenario.hash(&mut list_hasher);
            t.pending_approval_count.hash(&mut list_hasher);
            t.is_streaming.hash(&mut list_hasher);
            t.diff_added.hash(&mut list_hasher);
            t.diff_removed.hash(&mut list_hasher);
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
        guard.catalog = next_catalog;
        guard.threads = next_threads;
        guard.snapshots = next_snapshots;
        drop(guard);

        for ev in pending_events {
            let _ = self.events_tx.send(ev);
        }
    }
}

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
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::SendPrompt {
                thread_id: thread_id.to_owned(),
                prompt,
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
    ) -> DaemonResult<RemoteThreadSummary> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(DesktopRemoteCommand::SetThreadConfig {
                thread_id: thread_id.to_owned(),
                scenario,
                work_mode,
                model_id,
                agent_backend,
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

    fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent> {
        self.events_tx.subscribe()
    }
}

fn status_slug(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Idle => "idle",
        SessionStatus::Thinking => "thinking",
        SessionStatus::Streaming => "streaming",
        SessionStatus::RunningTools => "running_tools",
        SessionStatus::PendingApproval => "pending_approval",
        SessionStatus::WaitingUserInput => "waiting_user_input",
        SessionStatus::PlanReview => "plan_review",
        SessionStatus::Error => "error",
        SessionStatus::Completed => "completed",
    }
}

fn work_mode_slug(mode: WorkMode) -> &'static str {
    match mode {
        WorkMode::Act => "act",
        WorkMode::Plan => "plan",
        WorkMode::Auto => "auto",
    }
}

fn project_timeline_item(store: &DesktopStore, item: &TimelineItem) -> Option<RemoteTimelineItem> {
    match item {
        TimelineItem::UserMessage {
            id,
            text,
            timestamp,
            ..
        } => Some(RemoteTimelineItem::UserMessage {
            id: id.clone(),
            text: text.clone(),
            timestamp: timestamp.clone(),
        }),
        TimelineItem::AssistantTurn {
            id,
            model_id,
            agent_backend,
            thinking,
            work_log,
            markdown,
            is_streaming,
            duration_ms,
            tokens_in,
            tokens_out,
            ..
        } => Some(RemoteTimelineItem::AssistantTurn {
            id: id.clone(),
            model_id: model_id.clone(),
            agent_backend: agent_backend.map(|b| b.display_name().to_owned()),
            thinking_text: thinking.as_ref().map(|t| t.text.clone()),
            thinking_duration_ms: thinking.as_ref().map_or(0, |t| t.duration_ms),
            thinking_active: thinking.as_ref().is_some_and(|t| t.is_active),
            work_log: work_log
                .iter()
                .map(|w| RemoteWorkLogEntry {
                    id: w.id.clone(),
                    kind: format!("{:?}", w.kind).to_ascii_lowercase(),
                    title: w.title.clone(),
                    target: w.target.clone(),
                    status: format!("{:?}", w.status).to_ascii_lowercase(),
                    duration_ms: w.duration_ms,
                    summary: w.summary.clone(),
                    detail_output: truncate_str(&w.detail_output, 8_192),
                    diff_stats: w.diff_stats,
                })
                .collect(),
            markdown: markdown.clone(),
            is_streaming: *is_streaming,
            duration_ms: *duration_ms,
            tokens_in: *tokens_in,
            tokens_out: *tokens_out,
        }),
        TimelineItem::ApprovalCard {
            id,
            tier,
            tool_name,
            target,
            preview,
            reason,
            resolution,
        } => Some(RemoteTimelineItem::ApprovalCard {
            id: id.clone(),
            high_risk: *tier == ApprovalTier::HighRisk,
            tool_name: tool_name.clone(),
            target: target.clone(),
            preview: truncate_str(preview, 2_048),
            reason: reason.clone(),
            supports_session: store.supports_session_approval(id),
            resolution: resolution.map(|r| format!("{r:?}").to_ascii_lowercase()),
        }),
        TimelineItem::AskUserCard {
            id,
            question,
            options,
            multi_select,
            selected_ids,
            custom_note,
            submitted,
        } => Some(RemoteTimelineItem::AskUserCard {
            id: id.clone(),
            question: question.clone(),
            options: options
                .iter()
                .map(|o| RemoteQuestionOption {
                    id: o.id.clone(),
                    label: o.label.clone(),
                    description: o.description.clone(),
                })
                .collect(),
            multi_select: *multi_select,
            selected_ids: selected_ids.clone(),
            custom_note: custom_note.clone(),
            submitted: *submitted,
        }),
        TimelineItem::ProposedPlanCard {
            id,
            title,
            markdown,
            status,
            ..
        } => Some(RemoteTimelineItem::ProposedPlanCard {
            id: id.clone(),
            title: title.clone(),
            markdown: markdown.clone(),
            status: format!("{status:?}").to_ascii_lowercase(),
        }),
        TimelineItem::ContextCompaction {
            id,
            summary,
            before_messages,
            after_messages,
            timestamp,
            ..
        } => Some(RemoteTimelineItem::ContextCompaction {
            id: id.clone(),
            summary: summary.clone(),
            before_messages: *before_messages,
            after_messages: *after_messages,
            timestamp: timestamp.clone(),
        }),
        TimelineItem::ErrorBanner {
            id,
            title,
            detail,
            dismissed,
            ..
        } => Some(RemoteTimelineItem::ErrorBanner {
            id: id.clone(),
            title: title.clone(),
            detail: detail.clone(),
            dismissed: *dismissed,
        }),
        TimelineItem::SessionHandoff { .. } | TimelineItem::CheckpointMarker { .. } => None,
    }
}

fn project_diff_file(file: &DiffFile) -> RemoteDiffFile {
    RemoteDiffFile {
        id: file.id.clone(),
        path: file.path.clone(),
        status: file.status.badge().to_owned(),
        added: file.added,
        removed: file.removed,
        hunks: file
            .hunks
            .iter()
            .take(32)
            .map(|h| RemoteDiffHunk {
                header: h.header.clone(),
                lines: h
                    .lines
                    .iter()
                    .take(200)
                    .map(|l| RemoteDiffLine {
                        kind: match l.kind {
                            DiffLineKind::Added => "add".to_owned(),
                            DiffLineKind::Removed => "del".to_owned(),
                            DiffLineKind::Context => "ctx".to_owned(),
                        },
                        old_line: l.old_line,
                        new_line: l.new_line,
                        content: l.content.clone(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn compute_thread_fingerprint(
    thread: &Thread,
    scenario: &str,
    timeline: &[RemoteTimelineItem],
    diffs: &[RemoteDiffFile],
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    thread.title.hash(&mut h);
    status_slug(thread.status).hash(&mut h);
    thread.model_id.hash(&mut h);
    thread.agent_backend.display_name().hash(&mut h);
    work_mode_slug(thread.work_mode).hash(&mut h);
    scenario.hash(&mut h);
    thread.diff_added.hash(&mut h);
    thread.diff_removed.hash(&mut h);
    thread.last_activity_ms.hash(&mut h);
    if let Ok(tl_bytes) = serde_json::to_vec(timeline) {
        tl_bytes.hash(&mut h);
    }
    if let Ok(diff_bytes) = serde_json::to_vec(diffs) {
        diff_bytes.hash(&mut h);
    }
    h.finish()
}

fn truncate_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… (truncated)", &s[..end])
}

#[cfg(test)]
#[path = "remote_bridge_tests.rs"]
mod tests;
