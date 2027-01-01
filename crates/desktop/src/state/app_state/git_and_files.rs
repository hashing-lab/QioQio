use super::*;

impl DesktopStore {
    /// Resolves the live Git working directory targeted by Diff staging and Commit actions:
    /// respects `DiffScope::TaskWorktree` first, then the active thread's `active_workdir()`
    /// (including `WorkspaceStrategy::Worktree`), verified as a live Git checkout.
    #[must_use]
    pub fn active_git_action_workdir(&self) -> Option<PathBuf> {
        let dir = match &self.diff_scope {
            DiffScope::TaskWorktree { path, .. } => resolve_existing_dir(path),
            _ => self.active_workdir(),
        }?;
        detect_git_branch(&dir).map(|_| dir)
    }
}

impl AppState {
    pub fn new(store: DesktopStore) -> Self {
        Self {
            store,
            last_submitted_turn: None,
        }
    }

    /// Confirms switching agents from an active session: creates a brand-new thread bound to the
    /// target agent in the same workspace, preserves the original thread intact, and automatically
    /// sends the compressed conversation handoff prompt into the new session.
    /// Silently probes installed non-Antigravity ACP backends (currently ZCode) at startup
    /// so ZCode's account-backed ACP models (e.g. `account:bigmodel-individual-coding-plan\...`)
    /// are surfaced in QioQio's unified model picker without decrypting private credentials.
    /// Hard redline: NEVER probes `AgentBackend::AcpAntigravity` for cross-agent pooling.
    pub fn probe_installed_cross_agent_acp_models(&mut self, cx: &mut Context<Self>) {
        if self.store.disable_auto_acp_probe || self.store.config.use_in_memory_db {
            return;
        }
        if crate::infra::service::find_tool_binary(AgentBackend::AcpZcode.primary_binary())
            .is_some()
        {
            self.probe_acp_models_for_backend(AgentBackend::AcpZcode, false, cx);
        }
    }

    /// Opens the Edit Room Member modal and automatically probes official local ACP models when
    /// the member uses an external ACP runtime (so model suggestions populate without manual refresh).
    pub fn open_edit_room_member_modal_and_probe(
        &mut self,
        thread_id: &str,
        member_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.store.open_edit_room_member_modal(thread_id, member_id);
        if let Some(backend) = self
            .store
            .room_member_modal
            .as_ref()
            .map(|m| m.backend)
            .filter(|b| *b != AgentBackend::Native)
        {
            self.probe_acp_models_for_backend(backend, false, cx);
        }
    }

    /// Probes live ACP `session/new` `configOptions` (including available models & default)
    /// for `backend` in the background so the model picker reflects ONLY real models offered by
    /// the installed ACP adapter (never static fallbacks).
    pub fn probe_acp_models_for_backend(
        &mut self,
        backend: AgentBackend,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if backend == AgentBackend::Native || self.store.disable_auto_acp_probe {
            return;
        }
        if self.store.acp_probe_in_flight.contains(&backend) {
            return;
        }
        if !force && self.store.acp_config_options.contains_key(&backend) {
            self.store.sync_active_thread_model_for_acp(backend);
            return;
        }
        let workdir = self
            .store
            .active_workdir()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let rt = self.store.runtime.clone();
        self.store.acp_probe_in_flight.insert(backend);
        self.store.acp_probe_errors.remove(&backend);
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            let res =
                crate::state::live_turn::probe_acp_backend_config_options(backend, &workdir).await;
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(res) = rx.await else {
                let _ = weak.update(cx, |this, cx| {
                    this.store.acp_probe_in_flight.remove(&backend);
                    cx.notify();
                });
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                this.store.acp_probe_in_flight.remove(&backend);
                match res {
                    Ok(options) => {
                        this.store.acp_probe_errors.remove(&backend);
                        this.store.acp_config_options.insert(backend, options);
                        this.store.sync_active_thread_model_for_acp(backend);
                        this.store.refresh_persisted_thread_context_limits();
                    }
                    Err(err) => {
                        this.store.acp_probe_errors.insert(backend, err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn confirm_agent_switch_handoff(&mut self, cx: &mut Context<Self>) {
        let Some(req) = self.store.pending_agent_switch.take() else {
            return;
        };
        let handoff_prompt = self.store.build_session_handoff_prompt(
            &req.source_thread_id,
            req.from_backend,
            req.to_backend,
        );
        let src_thread = self
            .store
            .threads
            .iter()
            .find(|t| t.id == req.source_thread_id)
            .cloned();
        let proj_id = src_thread.as_ref().map(|t| t.project_id.clone());
        let carried_mode = src_thread
            .as_ref()
            .map(|t| t.work_mode)
            .unwrap_or(self.store.config.default_work_mode);
        let base_title: String = req.source_title.chars().take(40).collect();
        let new_title = format!("{base_title} · {}", req.to_backend.short_label());

        self.store.active_agent_backend = req.to_backend;
        if self.store.config.default_agent_backend != req.to_backend {
            self.store.config.default_agent_backend = req.to_backend;
            let _ = self.store.config.save(&self.store.config_path);
        }
        if req.to_backend != AgentBackend::Native {
            self.store.model_picker_provider = None;
        }
        let new_tid = self.store.create_thread(proj_id, Some(new_title));
        self.store
            .set_thread_agent_backend(&new_tid, req.to_backend);
        self.store.sync_active_thread_model_for_acp(req.to_backend);
        self.store.reconcile_active_reasoning_effort();
        self.probe_acp_models_for_backend(req.to_backend, false, cx);
        if let Some(t) = self.store.threads.iter_mut().find(|t| t.id == new_tid) {
            t.work_mode = carried_mode;
            let _ = self.store.db.upsert_thread(t);
        }
        self.store.primary_mode = PrimaryMode::Workspace;
        let maybe_job = self.store.submit_session_handoff(&req, &handoff_prompt);
        cx.notify();
        if let Some(job) = maybe_job {
            self.dispatch_turn_job(job, cx);
        }
    }

    /// Inspects the active project's real local Git repository (or connected Remote SSH host)
    /// on a background thread and updates `DiffPanel` hunks, file counts, branch name, local
    /// branches, worktrees, and `@file` index.
    pub fn refresh_live_git_diff(&self, cx: &mut Context<Self>) {
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(dir) = self.store.active_workdir() else {
            if let Some((host_spec, remote_wd)) = self.store.active_remote_ssh_target() {
                let params = self.remote_connect_params(&host_spec);
                let rt = self.store.runtime.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                rt.spawn(async move {
                    let Ok((host_key, client, host_info)) =
                        crate::state::app_state::remote_ssh_ops::connect_or_reuse_remote_client(
                            params,
                        )
                        .await
                    else {
                        return;
                    };
                    let wd = qioqio_daemon::RemotePath::from(remote_wd);
                    let files: Vec<String> = match client
                        .control_request(qioqio_daemon::RemoteControlRequest::ListDir {
                            path: Some(wd.clone()),
                            include_hidden: false,
                        })
                        .await
                    {
                        Ok(qioqio_daemon::RemoteControlResponse::ListDir { entries, .. }) => {
                            entries
                                .into_iter()
                                .map(|e| if e.is_dir { format!("{}/", e.name) } else { e.name })
                                .collect()
                        }
                        _ => Vec::new(),
                    };
                    let snap = match client
                        .control_request(qioqio_daemon::RemoteControlRequest::GitStatus {
                            workdir: wd.clone(),
                        })
                        .await
                    {
                        Ok(qioqio_daemon::RemoteControlResponse::GitStatus { status }) => {
                            let diff_text = match client
                                .control_request(qioqio_daemon::RemoteControlRequest::GitDiff {
                                    workdir: wd,
                                    path: None,
                                    staged: false,
                                    max_bytes: None,
                                })
                                .await
                            {
                                Ok(qioqio_daemon::RemoteControlResponse::GitDiff {
                                    diff, ..
                                }) => diff,
                                _ => String::new(),
                            };
                            Some(crate::state::remote_workspace::remote_git_to_snapshot(
                                &status, &diff_text,
                            ))
                        }
                        _ => None,
                    };
                    let _ = tx.send((host_key, client, host_info, snap, files));
                });
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    if let Ok((host_key, client, host_info, snap, files)) = rx.await {
                        let _ = weak.update(cx, |this, cx| {
                            this.cache_remote_client(host_key, client, host_info);
                            if let Some(snap) = snap {
                                this.store.apply_git_snapshot(&tid, snap);
                            }
                            if this.store.active_thread_id.as_deref() == Some(tid.as_str()) {
                                this.store.workspace_files = files;
                            }
                            this.sync_remote_thread_artifacts(tid.clone(), cx);
                            this.refresh_fact_cloud_live(cx);
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            return;
        };
        let repo_root_hint = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path));
        let default_branch_hint = self
            .store
            .active_project()
            .map(|p| p.default_branch.clone())
            .unwrap_or_default();
        let diff_scope = self.store.diff_scope.clone();
        let session_dir = self.store.thread_session_dir(&tid);
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let snap = match &diff_scope {
                DiffScope::BranchVsMain => {
                    inspect_branch_vs_main_git(&dir, &default_branch_hint)
                }
                DiffScope::TaskWorktree { path, .. } => resolve_existing_dir(path)
                    .map(|wt_dir| inspect_workspace_git(&wt_dir))
                    .unwrap_or_else(|| inspect_workspace_git(&dir)),
                DiffScope::Uncommitted | DiffScope::Checkpoint(_) => inspect_workspace_git(&dir),
            };
            let files = list_workspace_files(&dir, 500);
            let session_touched =
                super::session_files::load_session_touched_files(&session_dir, Some(&dir));
            let branches = git_list_branches(&dir);
            let wt_probe_dir = repo_root_hint.as_deref().unwrap_or(&dir);
            let worktrees = git_list_worktrees(wt_probe_dir);
            let _ = tx.send((snap, files, session_touched, branches, worktrees, dir, diff_scope));
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok((snap, files, session_touched, branches, worktrees, dir, scope_used)) =
                rx.await
            {
                let _ = weak.update(cx, |this, cx| {
                    if this.store.diff_scope == scope_used {
                        let is_task_wt = matches!(scope_used, DiffScope::TaskWorktree { .. });
                        if !is_task_wt || this.store.active_thread_id.as_deref() == Some(tid.as_str()) {
                            this.store.apply_git_snapshot_with_scope(&tid, snap, is_task_wt);
                        }
                    }
                    if let Some(main_branch) = worktrees
                        .iter()
                        .find(|wt| wt.is_main)
                        .and_then(|wt| wt.branch.clone())
                        && let Some(pid) = this
                            .store
                            .threads
                            .iter()
                            .find(|t| t.id == tid)
                            .map(|t| t.project_id.clone())
                        && let Some(proj) = this.store.projects.iter_mut().find(|p| p.id == pid)
                    {
                        proj.default_branch = main_branch;
                    }
                    if this.store.active_thread_id.as_deref() == Some(tid.as_str())
                        && this.store.active_workdir().as_deref() == Some(dir.as_path())
                    {
                        let switched_source =
                            this.store.session_touched_files_source.as_deref()
                                != Some(tid.as_str());
                        this.store.workspace_files = files;
                        this.store.workspace_files_source = Some((tid.clone(), dir));
                        if switched_source && !session_touched.is_empty() {
                            for grp in super::session_files::group_session_touched_files(
                                &session_touched,
                                &this.store.projects,
                            ) {
                                if grp.default_expanded {
                                    this.store.file_tree_expanded_dirs.insert(grp.dir_key);
                                }
                            }
                        }
                        this.store.session_touched_files = session_touched;
                        this.store.session_touched_files_source = Some(tid);
                        this.store.git_branches = branches;
                        this.store.git_worktrees = worktrees;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Reassigns an idle thread to `target_project_id` and immediately refreshes live workspace
    /// files / git status when that thread is currently selected.
    pub fn move_thread_to_project_live(
        &mut self,
        thread_id: &str,
        target_project_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.store.move_thread_to_project(thread_id, target_project_id) {
            return false;
        }
        if self.store.active_thread_id.as_deref() == Some(thread_id) {
            self.refresh_live_git_diff(cx);
        }
        cx.notify();
        true
    }

    /// Stages or unstages an individual unified diff hunk via `git apply --cached [--reverse]`,
    /// falling back to in-memory toggle for virtual demo presets.
    pub fn toggle_hunk_staged_live(
        &mut self,
        file_id: String,
        hunk_id: String,
        cx: &mut Context<Self>,
    ) {
        let maybe_real = self.store.active_git_action_workdir();
        let maybe_target = self
            .store
            .active_diffs()
            .iter()
            .find(|f| f.id == file_id)
            .and_then(|f| {
                f.hunks
                    .iter()
                    .find(|h| h.id == hunk_id)
                    .map(|h| (f.path.clone(), h.clone(), h.staged))
            });

        let (Some(dir), Some((rel_path, hunk, was_staged))) = (maybe_real, maybe_target) else {
            self.store.toggle_hunk_staged(&file_id, &hunk_id);
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let path_for_toast = rel_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_stage_hunk(&dir, &rel_path, &hunk, was_staged);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            let _ = (was_staged, path_for_toast);
                            this.store.toggle_hunk_staged(&file_id, &hunk_id);
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Hunk stage operation failed",
                                Some(err),
                            );
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }


}

fn git_ref_exists(dir: &std::path::Path, rev: &str) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn detect_default_base_branch(dir: &std::path::Path, hint: &str) -> Option<String> {
    if let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .output()
        && out.status.success()
    {
        let remote_ref = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if let Some(local) = remote_ref.strip_prefix("origin/")
            && !local.is_empty()
            && git_ref_exists(dir, local)
        {
            return Some(local.to_owned());
        }
        if !remote_ref.is_empty() && git_ref_exists(dir, &remote_ref) {
            return Some(remote_ref);
        }
    }
    for candidate in ["main", "master", "origin/main", "origin/master"] {
        if git_ref_exists(dir, candidate) {
            return Some(candidate.to_owned());
        }
    }
    let trimmed = hint.trim();
    if !trimmed.is_empty() && git_ref_exists(dir, trimmed) {
        return Some(trimmed.to_owned());
    }
    None
}

fn inspect_branch_vs_main_git(dir: &std::path::Path, default_branch_hint: &str) -> WorkspaceGitSnapshot {
    let Some(branch) = detect_git_branch(dir) else {
        return WorkspaceGitSnapshot::default();
    };
    let Some(base_branch) = detect_default_base_branch(dir, default_branch_hint) else {
        return WorkspaceGitSnapshot {
            is_git_repo: true,
            branch,
            files: Vec::new(),
            total_added: 0,
            total_removed: 0,
        };
    };
    let range = format!("{base_branch}...HEAD");
    let diff_out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["diff", &range, "-U3", "--no-color"])
        .output()
        .ok()
        .filter(|o| o.status.success());
    let files = diff_out
        .map(|o| crate::infra::git::parse_unified_diff(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    let total_added = files.iter().map(|f| f.added).sum();
    let total_removed = files.iter().map(|f| f.removed).sum();
    WorkspaceGitSnapshot {
        is_git_repo: true,
        branch,
        files,
        total_added,
        total_removed,
    }
}

mod turn_dispatch;

mod compare;

mod worktrees;

mod git_commands;

mod terminal;

mod undo;
