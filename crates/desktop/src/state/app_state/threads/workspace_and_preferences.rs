use super::*;

pub(in crate::state::app_state) const fn work_mode_to_local(
    mode: WorkMode,
) -> qioqio_daemon::local_session::LocalWorkMode {
    match mode {
        WorkMode::Act => qioqio_daemon::local_session::LocalWorkMode::Act,
        WorkMode::Plan => qioqio_daemon::local_session::LocalWorkMode::Plan,
        WorkMode::Auto => qioqio_daemon::local_session::LocalWorkMode::Auto,
        WorkMode::FullAccess => qioqio_daemon::local_session::LocalWorkMode::FullAccess,
    }
}

impl DesktopStore {
    pub fn set_active_status(&mut self, status: SessionStatus) {
        self.update_active_thread(|t| t.status = status);
        self.refresh_db_stats();
    }

    pub fn set_active_work_mode(&mut self, mode: WorkMode) {
        if self.config.default_work_mode != mode {
            self.config.default_work_mode = mode;
            let _ = self.config.save(&self.config_path);
        }
        self.set_active_thread_work_mode_only(mode);
    }

    pub(in crate::state::app_state) fn set_active_thread_work_mode_only(&mut self, mode: WorkMode) {
        if let Some(tid) = self.active_thread_id.clone() {
            self.set_thread_work_mode_only(&tid, mode);
        } else {
            self.refresh_db_stats();
        }
    }

    pub(crate) fn set_thread_work_mode_only(
        &mut self,
        thread_id: &str,
        mode: WorkMode,
    ) {
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.work_mode = mode;
            let _ = self.db.upsert_thread(t);
        }
        if let Some(handle) = self.local_sessions.get(thread_id) {
            let _ = handle.set_work_mode(work_mode_to_local(mode));
        }
        if mode == WorkMode::FullAccess {
            self.settle_pending_local_approvals_for_full_access(thread_id);
        }
        self.refresh_db_stats();
    }

    pub fn cycle_work_mode(&mut self) {
        let next = self
            .active_thread()
            .map(|t| t.work_mode)
            .unwrap_or(self.config.default_work_mode)
            .next();
        self.set_active_work_mode(next);
    }

    pub fn set_active_model(&mut self, model_id: &str) {
        self.apply_active_model_with_options(model_id, true, true);
    }

    pub(in crate::state::app_state) fn apply_active_model_with_options(
        &mut self,
        model_id: &str,
        close_picker: bool,
        persist_default: bool,
    ) {
        let limit = self.known_model_context_limit(model_id);
        let model_owned = model_id.to_string();
        if persist_default && !model_owned.trim().is_empty() {
            let backend = self.active_agent_backend;
            let prev = self.config.default_model_for_backend(backend).map(str::to_owned);
            if prev.as_deref() != Some(model_owned.trim()) {
                self.config.set_default_model_for_backend(backend, &model_owned);
                let _ = self.config.save(&self.config_path);
            }
        }
        self.update_active_thread(|t| {
            t.model_id = model_owned;
            t.context_limit_tokens = limit;
        });
        self.reconcile_active_reasoning_effort();
        if close_picker {
            self.model_picker_open = false;
            self.model_picker_focus_index = None;
        }
        self.refresh_db_stats();
    }

    pub fn set_active_reasoning_effort(&mut self, effort: ReasoningEffort) {
        if self.config.default_reasoning_effort != effort {
            self.config.default_reasoning_effort = effort;
            let _ = self.config.save(&self.config_path);
        }
        self.update_active_thread(|t| t.reasoning_effort = effort);
    }

    pub fn cycle_reasoning_effort(&mut self) {
        let next = self
            .active_thread()
            .map(|t| t.reasoning_effort)
            .unwrap_or(self.config.default_reasoning_effort)
            .next();
        self.set_active_reasoning_effort(next);
    }

    pub fn toggle_workspace_strategy(&mut self) {
        let is_currently_local = self
            .active_thread()
            .is_some_and(|t| matches!(t.workspace_strategy, WorkspaceStrategy::Local));
        if is_currently_local && !self.config.use_in_memory_db && !self.dev_mock_mode {
            let locale = self.active_locale();
            self.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(
                    locale,
                    "Worktree mode requires a local Git repository",
                    "Worktree 模式需要本地 Git 仓库",
                ),
                None,
            );
            return;
        }
        let prefix = self.config.worktree_prefix.clone();
        self.update_active_thread(|t| {
            t.workspace_strategy = match &t.workspace_strategy {
                WorkspaceStrategy::Local => WorkspaceStrategy::Worktree {
                    branch: format!("{prefix}{}", &t.id[..t.id.len().min(8)]),
                    path: format!(".worktrees/{}", t.id),
                },
                WorkspaceStrategy::Worktree { .. } => WorkspaceStrategy::Local,
            };
        });
    }

    pub fn set_context_usage_percent(&mut self, percent: u8) {
        let clamped = percent.min(100);
        self.update_active_thread(|t| {
            t.context_used_tokens = (t.context_limit_tokens * clamped as u64) / 100;
        });
    }

    pub fn set_theme_mode(&mut self, mode: ThemePreference) {
        self.config.theme_mode = mode;
        let _ = self.config.save(&self.config_path);
    }

    pub fn toggle_theme(&mut self) {
        self.config.theme_mode = self.config.theme_mode.toggle();
        let _ = self.config.save(&self.config_path);
    }

    pub fn toggle_density(&mut self) {
        self.config.density = self.config.density.toggle();
        let _ = self.config.save(&self.config_path);
    }

    pub fn set_auto_checkpoint(&mut self, enabled: bool) {
        self.config.auto_checkpoint = enabled;
        let _ = self.config.save(&self.config_path);
    }

    pub fn set_worktree_root_dir(&mut self, dir: Option<String>) {
        self.config.worktree_root_dir = dir
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let _ = self.config.save(&self.config_path);
    }

    /// Returns `true` once the active conversation has started (has at least one timeline item,
    /// an active local session/Room Host, or private Room turns), locking its environment,
    /// project, branch, and worktree binding against mid-session switches.
    #[must_use]
    pub fn is_active_thread_workspace_locked(&self) -> bool {
        if !self.active_timeline().is_empty() {
            return true;
        }
        self.active_thread_id.as_deref().is_some_and(|tid| {
            self.local_sessions.contains_key(tid)
                || self
                    .room_member_runtime
                    .iter()
                    .any(|((rt_tid, _), view)| rt_tid == tid && !view.private_turns.is_empty())
        })
    }

    /// Closes all transient Top Context Shelf popovers (`env`, `project`, `branch` / `worktree`).
    pub fn close_workspace_shelf_popovers(&mut self) {
        self.branch_switcher_open = false;
        self.branch_switcher_query.clear();
        self.branch_create_mode = false;
        self.project_switcher_open = false;
        self.project_switcher_query.clear();
        self.env_switcher_open = false;
        self.env_ssh_submenu_open = false;
    }

    /// Switches the workspace context to `project_id` from the Composer Top Context Shelf.
    /// Only permitted before a conversation starts (empty draft thread); once started, the session's
    /// workspace binding is locked and this call cleanly dismisses any shelf popover as a no-op.
    pub fn switch_active_thread_project(&mut self, project_id: &str) {
        self.close_workspace_shelf_popovers();
        if self.is_active_thread_workspace_locked() {
            return;
        }
        if project_id == NO_PROJECT_ID {
            self.switch_active_thread_to_no_project();
            return;
        }
        if !self.projects.iter().any(|p| p.id == project_id) {
            return;
        }
        if let Some(proj) = self.projects.iter_mut().find(|p| p.id == project_id) {
            proj.collapsed = false;
            let _ = self.db.upsert_project(proj);
        }
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
        {
            t.project_id = project_id.to_string();
            t.workspace_strategy = WorkspaceStrategy::Local;
            let _ = self.db.upsert_thread(t);
        }
        self.sync_draft_execution_location_from_active_thread();
        self.sync_terminal_cwd_to_active_project();
        self.refresh_local_skills();
        self.refresh_db_stats();
    }

    /// Switches the active empty draft thread into `"No Project"` / `"不在项目中工作"` mode,
    /// allocating an isolated per-session temporary workspace at `~/.qioqio/workspaces/<thread_id>/`.
    pub fn switch_active_thread_to_no_project(&mut self) {
        self.close_workspace_shelf_popovers();
        if self.is_active_thread_workspace_locked() {
            return;
        }
        self.ensure_no_project_sentinel();
        let tid = match self.active_thread_id.clone() {
            Some(id) => id,
            None => self.create_thread(Some(NO_PROJECT_ID.to_owned()), None),
        };
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.project_id = NO_PROJECT_ID.to_owned();
            t.workspace_strategy = WorkspaceStrategy::Local;
            t.diff_added = 0;
            t.diff_removed = 0;
            let _ = self.db.upsert_thread(t);
        }
        let _ = DesktopConfig::ensure_session_scratch_dir(&tid);
        self.git_branches.clear();
        self.git_worktrees.clear();
        self.diffs.insert(tid, Vec::new());
        self.selected_diff_file_id = None;
        self.sync_terminal_cwd_to_active_project();
        self.refresh_local_skills();
        self.refresh_db_stats();
    }

    /// Reassigns an idle thread to `target_project_id` (an existing user project or `NO_PROJECT_ID`),
    /// persisting the new binding to SQLite and clearing stale workspace/file indices when active.
    pub fn move_thread_to_project(&mut self, thread_id: &str, target_project_id: &str) -> bool {
        let Some(t_idx) = self.threads.iter().position(|t| t.id == thread_id) else {
            return false;
        };
        if self.threads[t_idx].status.is_active_work() || self.local_sessions.contains_key(thread_id)
        {
            return false;
        }
        if self.threads[t_idx].project_id == target_project_id {
            return false;
        }
        if target_project_id == NO_PROJECT_ID {
            self.ensure_no_project_sentinel();
            let _ = DesktopConfig::ensure_session_scratch_dir(thread_id);
        } else if let Some(proj) = self.projects.iter_mut().find(|p| p.id == target_project_id) {
            proj.collapsed = false;
            let _ = self.db.upsert_project(proj);
        } else {
            return false;
        }
        let Some(thread) = self.threads.get_mut(t_idx) else {
            return false;
        };
        thread.project_id = target_project_id.to_owned();
        if matches!(thread.workspace_strategy, WorkspaceStrategy::Worktree { .. }) {
            thread.workspace_strategy = WorkspaceStrategy::Local;
        }
        if target_project_id == NO_PROJECT_ID {
            thread.diff_added = 0;
            thread.diff_removed = 0;
        }
        let thread_clone = thread.clone();
        if let Err(err) = self.db.upsert_thread(&thread_clone) {
            tracing::warn!(%err, thread_id, target_project_id, "failed persisting thread project move");
            return false;
        }
        if self.active_thread_id.as_deref() == Some(thread_id) {
            self.workspace_files.clear();
            self.workspace_files_source = None;
            self.session_touched_files.clear();
            self.session_touched_files_source = None;
            self.file_tree_focus_dir = None;
            self.file_tree_expanded_dirs.clear();
            self.git_branches.clear();
            self.git_worktrees.clear();
            if target_project_id == NO_PROJECT_ID {
                self.diffs.insert(thread_id.to_owned(), Vec::new());
                self.selected_diff_file_id = None;
            }
            self.sync_draft_execution_location_from_active_thread();
            self.sync_terminal_cwd_to_active_project();
            self.refresh_local_skills();
        }
        self.refresh_db_stats();
        true
    }

    /// Switches the draft execution location (`This Computer` vs `Remote SSH`) on the Composer shelf.
    pub fn set_draft_execution_location(
        &mut self,
        loc: ExecutionLocationKind,
        remote_host: Option<String>,
    ) {
        self.close_workspace_shelf_popovers();
        if self.is_active_thread_workspace_locked() {
            return;
        }
        self.draft_execution_location = loc;
        match loc {
            ExecutionLocationKind::Local => {
                self.draft_remote_host = None;
                // If active project is remote, move the draft thread to the first local project or No Project.
                if self.active_project().is_some_and(Project::is_remote) {
                    let local_pid = self
                        .user_projects()
                        .find(|p| !p.is_remote())
                        .map(|p| p.id.clone());
                    if let Some(local_pid) = local_pid {
                        self.switch_active_thread_project(&local_pid);
                    } else {
                        self.switch_active_thread_to_no_project();
                    }
                }
            }
            ExecutionLocationKind::RemoteSsh => {
                self.draft_remote_host = remote_host
                    .map(|h| h.trim().to_owned())
                    .filter(|h| !h.is_empty())
                    .or_else(|| {
                        self.user_projects()
                            .find(|p| p.is_remote())
                            .and_then(|p| p.remote_host_id.clone())
                    });
                // If active project is local, move draft thread to a matching remote project or No Project.
                if self.active_project().is_some_and(|p| !p.is_remote()) {
                    let matching_remote = self
                        .user_projects()
                        .find(|p| {
                            p.is_remote()
                                && self
                                    .draft_remote_host
                                    .as_deref()
                                    .is_none_or(|h| p.remote_host_id.as_deref() == Some(h))
                        })
                        .map(|p| p.id.clone());
                    if let Some(rpid) = matching_remote {
                        self.switch_active_thread_project(&rpid);
                    } else {
                        self.ensure_no_project_sentinel();
                        if let Some(tid) = self.active_thread_id.clone()
                            && let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                        {
                            t.project_id = NO_PROJECT_ID.to_owned();
                            t.workspace_strategy = WorkspaceStrategy::Local;
                            let _ = self.db.upsert_thread(t);
                        }
                        self.git_branches.clear();
                        self.git_worktrees.clear();
                    }
                }
            }
        }
    }

    /// Creates a new project from the native `"Create Project"` (`创建项目`) modal without requiring Git.
    ///
    /// - Supports both local folders and remote SSH folders, OR pure named projects without an
    ///   attached folder (auto-creating a clean workspace folder under `~/.qioqio/projects/`).
    /// - Reuses the current empty unlocked draft thread when possible instead of spawning duplicates.
    pub fn create_project_from_modal(
        &mut self,
        raw_name: &str,
        source_folder: Option<&str>,
        remote_host: Option<&str>,
    ) -> Result<ProjectId, String> {
        let trimmed_name = raw_name.trim();
        let clean_folder = source_folder.map(str::trim).filter(|s| !s.is_empty());
        let clean_host = remote_host.map(str::trim).filter(|s| !s.is_empty());

        if trimmed_name.is_empty() && clean_folder.is_none() {
            return Err(tr(
                self.active_locale(),
                "Enter a project name or add a source folder.",
                "请输入项目名称或添加源文件夹。",
            )
            .to_owned());
        }

        // Remote SSH project creation
        if let Some(host) = clean_host {
            let remote_path = clean_folder.ok_or_else(|| {
                tr(
                    self.active_locale(),
                    "Select a remote folder via SSH first.",
                    "请先通过 SSH 选择远程文件夹。",
                )
                .to_owned()
            })?;
            let display_name = if trimmed_name.is_empty() {
                crate::state::remote_workspace::remote_project_display_name(remote_path, host)
            } else {
                trimmed_name.to_owned()
            };
            let id = format!("proj-ssh-{}", &Uuid::new_v4().to_string()[..8]);
            let proj = Project {
                id: id.clone(),
                name: display_name.clone(),
                root_path: remote_path.to_owned(),
                default_branch: String::new(),
                git_remote: format!("ssh://{host}"),
                collapsed: false,
                module_overrides: Default::default(),
                module_option_overrides: Default::default(),
                remote_host_id: Some(host.to_owned()),
            };
            let _ = self.db.upsert_project(&proj);
            self.projects.push(proj);
            if !self.is_active_thread_workspace_locked() && self.active_thread_id.is_some() {
                self.switch_active_thread_project(&id);
            } else {
                self.create_thread(Some(id.clone()), None);
            }
            self.new_project_modal = NewProjectModalState::default();
            return Ok(id);
        }

        // Local project creation (existing folder OR managed folder under ~/.qioqio/projects/)
        let target_dir = if let Some(folder) = clean_folder {
            let p = crate::infra::config::expand_tilde_path(folder);
            if !p.exists() {
                std::fs::create_dir_all(&p)
                    .map_err(|e| format!("failed creating folder '{}': {e}", p.display()))?;
            }
            p.canonicalize().unwrap_or(p)
        } else {
            let safe_slug: String = trimmed_name
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            let slug_trimmed = safe_slug.trim_matches('-');
            let base = if slug_trimmed.is_empty() {
                "project"
            } else {
                slug_trimmed
            };
            let root = DesktopConfig::managed_projects_root_dir();
            let mut candidate = root.join(base);
            if candidate.exists() {
                candidate = root.join(format!("{base}-{}", &Uuid::new_v4().to_string()[..6]));
            }
            std::fs::create_dir_all(&candidate)
                .map_err(|e| format!("failed creating project folder: {e}"))?;
            candidate.canonicalize().unwrap_or(candidate)
        };

        let root_str = target_dir.display().to_string();
        let display_name = if trimmed_name.is_empty() {
            target_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("project")
                .to_owned()
        } else {
            trimmed_name.to_owned()
        };
        let detected_branch = detect_git_branch(&target_dir).unwrap_or_default();
        let git_remote = if detected_branch.is_empty() {
            String::new()
        } else {
            format!("origin/{detected_branch}")
        };

        let proj_id = if let Some(existing) = self
            .projects
            .iter_mut()
            .find(|p| !p.is_remote() && !p.is_no_project_sentinel() && p.root_path == root_str)
        {
            if !trimmed_name.is_empty() {
                existing.name = display_name.clone();
            }
            existing.default_branch = detected_branch.clone();
            existing.collapsed = false;
            let _ = self.db.upsert_project(existing);
            existing.id.clone()
        } else {
            let id = format!("proj-{}", &Uuid::new_v4().to_string()[..8]);
            let proj = Project {
                id: id.clone(),
                name: display_name.clone(),
                root_path: root_str.clone(),
                default_branch: detected_branch.clone(),
                git_remote,
                collapsed: false,
                module_overrides: read_project_profile_module_overrides(&target_dir),
                module_option_overrides: crate::domain::read_project_profile_module_option_overrides(&target_dir),
                remote_host_id: None,
            };
            let _ = self.db.upsert_project(&proj);
            self.projects.push(proj);
            id
        };

        let tid = if !self.is_active_thread_workspace_locked() && self.active_thread_id.is_some() {
            self.switch_active_thread_project(&proj_id);
            self.active_thread_id.clone().unwrap_or_default()
        } else {
            self.create_thread(Some(proj_id.clone()), None)
        };

        if let Some(slot) = self.terminals.get_mut(self.active_terminal_idx) {
            *slot = EmbeddedTerminal::new(
                slot.id.clone(),
                format!("{} · {display_name}", default_shell_name()),
                root_str.clone(),
            );
        }

        if !detected_branch.is_empty() {
            let snap = inspect_workspace_git(&target_dir);
            self.apply_git_snapshot(&tid, snap);
            self.git_branches = git_list_branches(&target_dir);
            self.git_worktrees = git_list_worktrees(&target_dir);
        } else {
            self.git_branches.clear();
            self.git_worktrees.clear();
        }
        self.refresh_local_skills();
        self.refresh_db_stats();
        self.new_project_modal = NewProjectModalState::default();
        Ok(proj_id)
    }

    pub fn set_show_developer_tools(&mut self, enabled: bool) {
        self.config.show_developer_tools = enabled;
        self.prune_disabled_dev_dock();
        let _ = self.config.save(&self.config_path);
    }

    /// Returns `true` when developer / mock tools are explicitly enabled (Dev Panel mock toggle,
    /// Settings → Advanced "Show Developer Panel controls", or `QIOQIO_DEV_MOCK=1`).
    #[must_use]
    pub fn is_dev_mode(&self) -> bool {
        self.dev_mock_mode
            || self.config.show_developer_tools
            || DesktopConfig::dev_mock_enabled()
    }
}
