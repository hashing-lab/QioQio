use super::*;

impl DesktopStore {
    /// Atomically exchanges draft attachments whenever navigation changes the target session.
    fn switch_composer_thread(&mut self, next: Option<ThreadId>) {
        if self.active_thread_id == next {
            return;
        }
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.blackboard_ui.reset_thread_transient();
        self.focused_event_id = None;
        let prev = std::mem::replace(&mut self.active_thread_id, next.clone());
        let chips = std::mem::take(&mut self.composer_chips);
        if !chips.is_empty()
            && prev.as_ref().is_none_or(|id| self.threads.iter().any(|t| &t.id == id))
        {
            self.inactive_composer_chips.insert(prev, chips);
        }
        self.composer_chips = self.inactive_composer_chips.remove(&next).unwrap_or_default();
        self.dismiss_composer_popup();
        self.reset_prompt_history_navigation();
        self.attachment_preview = None;
    }

    pub fn select_thread(&mut self, thread_id: &str) {
        if self.threads.iter().any(|t| t.id == thread_id) {
            self.switch_composer_thread(Some(thread_id.to_string()));
            self.primary_mode = PrimaryMode::Workspace;
            self.page_nav_stack.clear();
            if self.nav_history.get(self.nav_index).map(String::as_str) != Some(thread_id) {
                if self.nav_index + 1 < self.nav_history.len() {
                    self.nav_history.truncate(self.nav_index + 1);
                }
                self.nav_history.push(thread_id.to_string());
                self.nav_index = self.nav_history.len().saturating_sub(1);
            }
            if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
                t.unread = false;
                let _ = self.db.upsert_thread(t);
            }
            if !self.config.use_in_memory_db {
                self.reconcile_thread_projection_from_runtime(thread_id);
                self.sync_cli_todos_if_empty(thread_id);
            }
            self.summary_expand.quick_add_target = None;
            self.close_workspace_shelf_popovers();
            self.sync_draft_execution_location_from_active_thread();
            if self.is_active_thread_no_project() {
                let _ = DesktopConfig::ensure_session_scratch_dir(thread_id);
            }
            self.active_agent_backend = self.thread_agent_backend(thread_id);
            self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
            self.focused_timeline_item_id = None;
            self.active_timeline_dot_idx = None;
            self.timeline_scrolled_up = false;
            self.pending_scroll_to_bottom = true;
            self.pending_restore_scroll_y = None;
            self.sync_terminal_cwd_to_active_project();
            self.refresh_local_skills();
            self.refresh_db_stats();
        }
    }

    /// Pushes current UI location & ephemeral picker/scroll context before navigating to a
    /// secondary page (`Resources`, `Integrations`, `Settings`) without interrupting live runs.
    pub fn navigate_to_mode(
        &mut self,
        mode: PrimaryMode,
        timeline_scroll_offset_y: f32,
        restore_model_picker: bool,
    ) {
        let already_there = self.primary_mode == mode && !restore_model_picker;
        if !already_there {
            self.page_nav_stack.push(NavSnapshot {
                primary_mode: self.primary_mode,
                resources_tab: self.resources_tab,
                integrations_tab: self.integrations_tab,
                settings_tab: self.settings_tab,
                active_thread_id: self.active_thread_id.clone(),
                timeline_scroll_offset_y,
                restore_model_picker,
                model_picker_provider: self.model_picker_provider.clone(),
                model_picker_query: self.model_picker_query.clone(),
            });
            if self.page_nav_stack.len() > 24 {
                self.page_nav_stack.remove(0);
            }
        }
        self.model_picker_open = false;
        self.context_popover_open = false;
        self.branch_switcher_open = false;
        self.branch_create_mode = false;
        self.project_switcher_open = false;
        self.env_switcher_open = false;
        self.env_ssh_submenu_open = false;
        self.dismiss_composer_popup();
        self.primary_mode = mode;
    }

    /// Navigates into `PrimaryMode::Settings` on a specific `SettingsTab` (such as
    /// `ModelProviders` or `Extensions`), recording a `NavSnapshot` so `← Back` restores
    /// the prior workspace thread, scroll position, and optional model picker cleanly.
    pub fn navigate_to_settings_tab(
        &mut self,
        tab: SettingsTab,
        timeline_scroll_offset_y: f32,
        restore_model_picker: bool,
    ) {
        let already_there = self.primary_mode == PrimaryMode::Settings
            && self.settings_tab == tab
            && !restore_model_picker;
        if !already_there {
            self.page_nav_stack.push(NavSnapshot {
                primary_mode: self.primary_mode,
                resources_tab: self.resources_tab,
                integrations_tab: self.integrations_tab,
                settings_tab: self.settings_tab,
                active_thread_id: self.active_thread_id.clone(),
                timeline_scroll_offset_y,
                restore_model_picker,
                model_picker_provider: self.model_picker_provider.clone(),
                model_picker_query: self.model_picker_query.clone(),
            });
            if self.page_nav_stack.len() > 24 {
                self.page_nav_stack.remove(0);
            }
        }
        self.model_picker_open = false;
        self.context_popover_open = false;
        self.branch_switcher_open = false;
        self.branch_create_mode = false;
        self.project_switcher_open = false;
        self.env_switcher_open = false;
        self.env_ssh_submenu_open = false;
        self.dismiss_composer_popup();
        self.primary_mode = PrimaryMode::Settings;
        self.settings_tab = tab;
    }

    /// Navigates back to the previous page snapshot, preserving draft, model filter, scroll position,
    /// and active runtime/thread without mutating config or interrupting running tasks.
    pub fn navigate_page_back(&mut self) -> Option<NavSnapshot> {
        let snap = self.page_nav_stack.pop()?;
        self.primary_mode = snap.primary_mode;
        self.resources_tab = snap.resources_tab;
        self.integrations_tab = snap.integrations_tab;
        self.settings_tab = snap.settings_tab;
        if let Some(ref tid) = snap.active_thread_id
            && self.threads.iter().any(|t| t.id == *tid)
        {
            self.switch_composer_thread(Some(tid.clone()));
            self.active_agent_backend = self.thread_agent_backend(tid);
        }
        self.model_picker_provider = snap.model_picker_provider.clone();
        self.model_picker_query = snap.model_picker_query.clone();
        if snap.restore_model_picker && self.primary_mode == PrimaryMode::Workspace {
            self.model_picker_open = true;
            self.model_picker_focus_index = None;
        }
        if self.primary_mode == PrimaryMode::Workspace {
            self.pending_restore_scroll_y = Some(snap.timeline_scroll_offset_y);
        }
        Some(snap)
    }

    /// Returns the effective local on-disk working directory for the active thread:
    /// - For `"No Project"` (`NO_PROJECT_ID`) local sessions: isolated per-session directory
    ///   `~/.qioqio/workspaces/<thread_id>/`.
    /// - For isolated Git Worktree sessions: the linked worktree path.
    /// - For local projects: the project's root directory (returns `None` for remote SSH projects).
    #[must_use]
    pub fn active_workdir(&self) -> Option<PathBuf> {
        if let Some(thread) = self.active_thread()
            && thread.project_id == NO_PROJECT_ID
        {
            if self.draft_execution_location == ExecutionLocationKind::RemoteSsh {
                return None;
            }
            return Some(DesktopConfig::session_scratch_dir(&thread.id));
        }
        let project = self.active_project()?;
        if project.is_remote() {
            return None;
        }
        let project_root = resolve_existing_dir(&project.root_path);
        if let Some(WorkspaceStrategy::Worktree { path, .. }) =
            self.active_thread().map(|t| &t.workspace_strategy)
        {
            if let Some(abs) = resolve_existing_dir(path) {
                return Some(abs);
            }
            if let Some(ref root) = project_root {
                let joined = root.join(path);
                if joined.is_dir() {
                    return Some(joined);
                }
            }
        }
        project_root
    }

    /// Synchronizes `draft_execution_location` and `draft_remote_host` from the currently active
    /// thread's project binding (Local by default, RemoteSsh when bound to a remote SSH project).
    pub fn sync_draft_execution_location_from_active_thread(&mut self) {
        let active_proj_remote = self.active_project().map(|proj| {
            proj.remote_host_id
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(ToOwned::to_owned)
        });
        match active_proj_remote {
            Some(Some(host)) => {
                self.draft_execution_location = ExecutionLocationKind::RemoteSsh;
                self.draft_remote_host = Some(host);
            }
            Some(None) => {
                self.draft_execution_location = ExecutionLocationKind::Local;
                self.draft_remote_host = None;
            }
            None if self.draft_execution_location != ExecutionLocationKind::RemoteSsh => {
                self.draft_execution_location = ExecutionLocationKind::Local;
                self.draft_remote_host = None;
            }
            None => {}
        }
    }

    pub(super) fn sync_terminal_cwd_to_active_project(&mut self) {
        if let Some(dir) = self.active_workdir()
            && let Some(term) = self.terminals.get_mut(self.active_terminal_idx)
            && !term.has_live_pty()
        {
            let dir_str = dir.display().to_string();
            if term.cwd != dir_str {
                term.set_cwd(dir_str);
            }
        }
    }

    pub fn apply_git_snapshot(&mut self, thread_id: &str, snap: WorkspaceGitSnapshot) {
        if !snap.is_git_repo {
            return;
        }
        let thread_info = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| (t.project_id.clone(), t.workspace_strategy.is_worktree()));
        if let Some((pid, false)) = thread_info
            && let Some(p) = self.projects.iter_mut().find(|p| p.id == pid)
        {
            p.default_branch = snap.branch.clone();
        }
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            if let WorkspaceStrategy::Worktree { ref mut branch, .. } = t.workspace_strategy {
                *branch = snap.branch.clone();
            }
            t.diff_added = snap.total_added;
            t.diff_removed = snap.total_removed;
            let _ = self.db.upsert_thread(t);
        }
        let keep_sel = self.selected_diff_file_id.as_deref().and_then(|sel| {
            snap.files
                .iter()
                .find(|f| f.id == sel)
                .map(|f| f.id.clone())
        });
        let first_id = snap.files.first().map(|f| f.id.clone());
        self.diffs.insert(thread_id.to_owned(), snap.files);
        if self.active_thread_id.as_deref() == Some(thread_id) {
            self.selected_diff_file_id = keep_sel.or(first_id);
        }
    }

    pub fn can_navigate_back(&self) -> bool {
        self.nav_index > 0
    }

    pub fn can_navigate_forward(&self) -> bool {
        self.nav_index + 1 < self.nav_history.len()
    }

    pub fn navigate_back(&mut self) {
        if !self.page_nav_stack.is_empty() {
            self.navigate_page_back();
            return;
        }
        if self.nav_index > 0 {
            self.nav_index -= 1;
            if let Some(id) = self.nav_history.get(self.nav_index).cloned() {
                self.primary_mode = PrimaryMode::Workspace;
                self.switch_composer_thread(Some(id.clone()));
                self.active_agent_backend = self.thread_agent_backend(&id);
                self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
                self.sync_terminal_cwd_to_active_project();
                self.refresh_local_skills();
            }
        }
    }

    pub fn navigate_forward(&mut self) {
        if self.nav_index + 1 < self.nav_history.len() {
            self.nav_index += 1;
            if let Some(id) = self.nav_history.get(self.nav_index).cloned() {
                self.primary_mode = PrimaryMode::Workspace;
                self.switch_composer_thread(Some(id.clone()));
                self.active_agent_backend = self.thread_agent_backend(&id);
                self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
                self.sync_terminal_cwd_to_active_project();
                self.refresh_local_skills();
            }
        }
    }

    pub fn add_project_from_path(&mut self, path: &std::path::Path) {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let root_str = canonical.display().to_string();
        let name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("local-project")
            .to_string();
        let detected_branch = detect_git_branch(&canonical).unwrap_or_else(|| "main".into());

        let proj_id = if let Some(existing) =
            self.projects.iter_mut().find(|p| p.root_path == root_str)
        {
            existing.default_branch = detected_branch.clone();
            existing.collapsed = false;
            if existing.module_overrides.is_empty() {
                existing.module_overrides = read_project_profile_module_overrides(&canonical);
            }
            existing.id.clone()
        } else {
            let id = format!("proj-{}", &Uuid::new_v4().to_string()[..8]);
            let proj = Project {
                id: id.clone(),
                name: name.clone(),
                root_path: root_str.clone(),
                default_branch: detected_branch.clone(),
                git_remote: format!("origin/{detected_branch}"),
                collapsed: false,
                module_overrides: read_project_profile_module_overrides(&canonical),
                remote_host_id: None,
            };
            let _ = self.db.upsert_project(&proj);
            self.projects.push(proj);
            id
        };

        let tid = self.create_thread(Some(proj_id), Some("New thread".into()));
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid) {
            t.workspace_strategy = WorkspaceStrategy::Local;
            let _ = self.db.upsert_thread(t);
        }

        // Re-initialize active terminal inside the real local directory so `live shell` is ready immediately.
        if let Some(slot) = self.terminals.get_mut(self.active_terminal_idx) {
            *slot = EmbeddedTerminal::new(
                slot.id.clone(),
                format!("{} · {name}", default_shell_name()),
                root_str.clone(),
            );
        }

        let snap = inspect_workspace_git(&canonical);
        self.apply_git_snapshot(&tid, snap);
        self.git_branches = git_list_branches(&canonical);
        self.git_worktrees = git_list_worktrees(&canonical);
        self.refresh_local_skills();

        let _ = self.db.seed_snapshot(&self.current_snapshot());
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Success,
            format!("Opened project `{name}`"),
            Some(root_str),
        );
    }

    pub fn toggle_onboarding_agent(&mut self, agent_name: &str) {
        if let Some(pos) = self
            .onboarding_enabled_agents
            .iter()
            .position(|a| a == agent_name)
        {
            self.onboarding_enabled_agents.remove(pos);
        } else {
            self.onboarding_enabled_agents.push(agent_name.to_string());
        }
    }

    pub(super) fn is_default_draft_title(title: &str) -> bool {
        matches!(title, "New thread" | "New agent thread")
    }

    fn is_empty_draft_thread(&self, thread: &Thread) -> bool {
        Self::is_default_draft_title(&thread.title)
            && thread.status == SessionStatus::Idle
            && !thread.pinned
            && !thread.archived
            && self.timelines.get(&thread.id).is_none_or(Vec::is_empty)
            && self.composer_draft_text(Some(&thread.id)).is_empty()
            && (if self.active_thread_id.as_deref() == Some(thread.id.as_str()) {
                self.composer_chips.is_empty()
            } else {
                self.inactive_composer_chips
                    .get(&Some(thread.id.clone()))
                    .is_none_or(Vec::is_empty)
            })
            && thread.diff_added == 0
            && thread.diff_removed == 0
    }

    pub(super) fn deduplicate_empty_draft_threads(&mut self) {
        let draft_ids: Vec<ThreadId> = self
            .threads
            .iter()
            .filter(|t| self.is_empty_draft_thread(t))
            .map(|t| t.id.clone())
            .collect();

        if draft_ids.is_empty() {
            return;
        }

        let keep_id = self
            .active_thread_id
            .as_ref()
            .filter(|active| draft_ids.iter().any(|id| id == *active))
            .cloned()
            .unwrap_or_else(|| draft_ids[0].clone());

        let mut changed = false;
        for dup_id in draft_ids {
            if dup_id == keep_id {
                continue;
            }
            self.threads.retain(|t| t.id != dup_id);
            self.timelines.remove(&dup_id);
            self.diffs.remove(&dup_id);
            self.queued_messages.remove(&dup_id);
            let _ = self.db.delete_thread(&dup_id);
            changed = true;
        }

        if let Some(kept) = self.threads.iter_mut().find(|t| t.id == keep_id)
            && kept.title != "New thread"
        {
            kept.title = "New thread".to_string();
            let _ = self.db.upsert_thread(kept);
            changed = true;
        }

        if changed {
            self.refresh_db_stats();
        }
    }

    pub fn create_thread(&mut self, project_id: Option<String>, title: Option<String>) -> ThreadId {
        let is_draft_request = title.as_deref().is_none_or(Self::is_default_draft_title);

        if is_draft_request
            && let Some(existing_id) = self
                .threads
                .iter()
                .find(|t| self.is_empty_draft_thread(t))
                .map(|t| t.id.clone())
        {
            let target_proj_id = project_id.clone();
            if let Some(t) = self.threads.iter_mut().find(|t| t.id == existing_id) {
                if let Some(pid) = target_proj_id {
                    t.project_id = pid;
                }
                t.title = "New thread".to_string();
                t.updated_at = "just now".to_string();
                t.last_activity_ms = Utc::now().timestamp_millis();
                let proj_to_expand = t.project_id.clone();
                let _ = self.db.upsert_thread(t);
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == proj_to_expand) {
                    proj.collapsed = false;
                }
            }
            self.select_thread(&existing_id);
            tracing::info!(thread_id = %existing_id, "reused existing empty draft thread");
            return existing_id;
        }

        let proj_id = match project_id
            .or_else(|| self.active_thread().map(|t| t.project_id.clone()))
            .or_else(|| self.user_projects().next().map(|p| p.id.clone()))
        {
            Some(pid) => pid,
            None => {
                self.ensure_no_project_sentinel();
                NO_PROJECT_ID.to_owned()
            }
        };
        if proj_id == NO_PROJECT_ID {
            self.ensure_no_project_sentinel();
        }

        let id = format!("th-{}", &Uuid::new_v4().to_string()[..8]);
        if proj_id == NO_PROJECT_ID {
            let _ = DesktopConfig::ensure_session_scratch_dir(&id);
        }
        let initial_model_id = if self.active_agent_backend == AgentBackend::Native {
            self.config.default_model_id.clone()
        } else {
            self.effective_turn_model_id(&id, self.active_agent_backend)
        };
        let initial_limit = self.known_model_context_limit(&initial_model_id);
        let thread = Thread {
            id: id.clone(),
            project_id: proj_id,
            title: title.unwrap_or_else(|| "New thread".to_string()),
            pinned: false,
            status: SessionStatus::Idle,
            work_mode: self.config.default_work_mode,
            workspace_strategy: WorkspaceStrategy::Local,
            model_id: initial_model_id,
            agent_backend: self.active_agent_backend,
            reasoning_effort: self.config.default_reasoning_effort,
            context_used_tokens: 0,
            context_limit_tokens: initial_limit,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 0,
            diff_removed: 0,
            updated_at: "just now".to_string(),
            created_at_ms: Utc::now().timestamp_millis(),
            last_activity_ms: Utc::now().timestamp_millis(),
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            scenario_id: None,
        };
        let _ = self.db.upsert_thread(&thread);
        if let Some(proj) = self.projects.iter_mut().find(|p| p.id == thread.project_id) {
            proj.collapsed = false;
        }
        self.threads.insert(0, thread);
        self.timelines.insert(id.clone(), Vec::new());
        self.diffs.insert(id.clone(), Vec::new());
        self.thread_backends
            .insert(id.clone(), self.active_agent_backend);
        self.select_thread(&id);
        tracing::info!(thread_id = %id, "created new thread");
        id
    }

    pub fn toggle_pin_thread(&mut self, thread_id: &str) {
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.pinned = !t.pinned;
            t.pinned_at_ms = if t.pinned {
                Utc::now().timestamp_millis()
            } else {
                0
            };
            let _ = self.db.upsert_thread(t);
            self.refresh_db_stats();
        }
    }

    /// Archives a thread non-destructively (removing it from active sidebar groups while keeping
    /// full history restorable). Active streams are stopped safely before archiving.
    pub fn archive_thread(&mut self, thread_id: &str) {
        let Some((was_working, project_id, title)) = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| (t.status.is_active_work(), t.project_id.clone(), t.title.clone()))
        else {
            return;
        };
        if was_working {
            self.stop_thread_quietly(thread_id);
        }
        let now_ms = Utc::now().timestamp_millis();
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.archived = true;
            t.archived_at_ms = now_ms;
            t.pinned = false;
            t.pinned_at_ms = 0;
            t.unread = false;
            let _ = self.db.upsert_thread(t);
        }
        if self.active_thread_id.as_deref() == Some(thread_id) {
            let next_id = self
                .threads
                .iter()
                .filter(|t| !t.archived && t.project_id == project_id)
                .max_by_key(|t| t.last_activity_ms)
                .or_else(|| {
                    self.threads
                        .iter()
                        .filter(|t| !t.archived)
                        .max_by_key(|t| t.last_activity_ms)
                })
                .map(|t| t.id.clone());
            self.switch_composer_thread(next_id);
            if let Some(ref nid) = self.active_thread_id {
                self.active_agent_backend = self.thread_agent_backend(nid);
            }
        }
        self.refresh_db_stats();
        let locale = self.active_locale();
        let toast_title = if was_working {
            match locale {
                crate::i18n::Locale::EnUs => "Stopped & archived chat",
                crate::i18n::Locale::ZhCn => "已停止并归档对话",
            }
        } else {
            match locale {
                crate::i18n::Locale::EnUs => "Archived chat",
                crate::i18n::Locale::ZhCn => "已归档对话",
            }
        };
        self.push_toast(ToastLevel::Info, toast_title, Some(title));
    }

    /// Restores an archived thread back into its project group and focuses it.
    pub fn unarchive_thread(&mut self, thread_id: &str) {
        let mut restored_project: Option<ProjectId> = None;
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            t.archived = false;
            t.archived_at_ms = 0;
            restored_project = Some(t.project_id.clone());
            let _ = self.db.upsert_thread(t);
        }
        if let Some(pid) = restored_project {
            if let Some(proj) = self.projects.iter_mut().find(|p| p.id == pid) {
                proj.collapsed = false;
                let _ = self.db.upsert_project(proj);
            }
            self.select_thread(thread_id);
        }
        self.refresh_db_stats();
    }

    /// Toggles archived status for `thread_id`.
    pub fn toggle_archive_thread(&mut self, thread_id: &str) {
        let is_archived = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .is_some_and(|t| t.archived);
        if is_archived {
            self.unarchive_thread(thread_id);
        } else {
            self.archive_thread(thread_id);
        }
    }

    /// Returns the actual Agent Runtime bound to `thread_id` (never derived from `model_id`).
    #[must_use]
    pub fn thread_agent_backend(&self, thread_id: &str) -> AgentBackend {
        if let Some(&backend) = self.thread_backends.get(thread_id) {
            return backend;
        }
        self.threads
            .iter()
            .find(|t| t.id == thread_id)
            .map(|t| t.agent_backend)
            .unwrap_or_default()
    }

    /// Binds `thread_id` to `backend` across in-memory map, `Thread`, and SQLite persistence.
    pub fn set_thread_agent_backend(&mut self, thread_id: &str, backend: AgentBackend) {
        self.thread_backends.insert(thread_id.to_owned(), backend);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == thread_id)
            && t.agent_backend != backend
        {
            t.agent_backend = backend;
            let _ = self.db.upsert_thread(t);
        }
    }

    pub fn delete_thread(&mut self, thread_id: &str) {
        let was_no_project = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .is_some_and(|t| t.project_id == NO_PROJECT_ID);
        self.threads.retain(|t| t.id != thread_id);
        let draft_key = Some(thread_id.to_owned());
        self.composer_draft_text.remove(&draft_key);
        self.inactive_composer_chips.remove(&draft_key);
        self.timelines.remove(thread_id);
        self.diffs.remove(thread_id);
        self.queued_messages.remove(thread_id);
        self.invalidate_composer_suggestion(thread_id);
        self.thread_backends.remove(thread_id);
        self.nav_history.retain(|id| id != thread_id);
        if self.nav_index >= self.nav_history.len() {
            self.nav_index = self.nav_history.len().saturating_sub(1);
        }
        for snap in &mut self.page_nav_stack {
            if snap.active_thread_id.as_deref() == Some(thread_id) {
                snap.active_thread_id = None;
            }
        }
        let _ = self.db.delete_thread(thread_id);
        // Clean up empty per-session scratch workspace directory safely (never touch non-empty dirs).
        if was_no_project {
            let root = DesktopConfig::scratch_workspaces_root_dir();
            let dir = DesktopConfig::session_scratch_dir(thread_id);
            if dir.starts_with(&root) && dir.is_dir() {
                let _ = std::fs::remove_dir(&dir);
            }
        }
        if self.active_thread_id.as_deref() == Some(thread_id) {
            let next_id = self
                .threads
                .iter()
                .find(|t| !t.archived)
                .or_else(|| self.threads.first())
                .map(|t| t.id.clone());
            self.switch_composer_thread(next_id);
            if let Some(ref next_id) = self.active_thread_id {
                self.active_agent_backend = self.thread_agent_backend(next_id);
            }
        }
        self.refresh_db_stats();
    }

    pub fn toggle_project_collapsed(&mut self, project_id: &str) {
        if let Some(p) = self.projects.iter_mut().find(|p| p.id == project_id) {
            p.collapsed = !p.collapsed;
            let _ = self.db.upsert_project(p);
        }
    }

    /// Removes a project and its sessions cleanly (refusing if any session in the project is active).
    pub fn remove_project(&mut self, project_id: &str) -> Result<(), String> {
        if project_id == NO_PROJECT_ID {
            return Err("System scratch workspace cannot be removed".to_owned());
        }
        if self
            .threads
            .iter()
            .any(|t| t.project_id == project_id && t.status.is_active_work())
        {
            return Err("Stop active sessions in this project before removing it".to_owned());
        }
        let removed_ids: Vec<ThreadId> = self
            .threads
            .iter()
            .filter(|t| t.project_id == project_id)
            .map(|t| t.id.clone())
            .collect();
        for tid in removed_ids {
            self.delete_thread(&tid);
        }
        self.projects.retain(|p| p.id != project_id);
        if self.sidebar_project_filter.as_deref() == Some(project_id) {
            self.sidebar_project_filter = None;
        }
        if self.modules_selected_project_id.as_deref() == Some(project_id) {
            self.modules_selected_project_id = None;
        }
        let _ = self.db.delete_project(project_id);
        self.refresh_db_stats();
        Ok(())
    }

    pub fn add_mock_project(&mut self) {
        let idx = self.projects.len() + 1;
        let id = format!("proj-custom-{idx}");
        let name = format!("service-repo-{idx}");
        self.projects.push(Project {
            id: id.clone(),
            name: name.clone(),
            root_path: format!("~/workspace/{name}"),
            default_branch: "main".into(),
            git_remote: "origin/main".into(),
            collapsed: false,
            module_overrides: Default::default(),
            remote_host_id: None,
        });
        let _ = self.db.seed_snapshot(&self.current_snapshot());
        self.refresh_db_stats();
        self.push_toast(
            ToastLevel::Success,
            format!("Added project `{name}`"),
            Some("Mock repository attached to sidebar".into()),
        );
    }

    pub(super) fn update_active_thread(&mut self, f: impl FnOnce(&mut Thread)) {
        if let Some(id) = self.active_thread_id.as_deref()
            && let Some(t) = self.threads.iter_mut().find(|t| t.id == id)
        {
            f(t);
            let _ = self.db.upsert_thread(t);
        }
    }

    pub fn set_active_status(&mut self, status: SessionStatus) {
        self.update_active_thread(|t| t.status = status);
        self.refresh_db_stats();
    }

    pub fn set_active_work_mode(&mut self, mode: WorkMode) {
        self.update_active_thread(|t| t.work_mode = mode);
        self.refresh_db_stats();
    }

    pub fn cycle_work_mode(&mut self) {
        self.update_active_thread(|t| t.work_mode = t.work_mode.next());
        self.refresh_db_stats();
    }

    pub fn set_active_model(&mut self, model_id: &str) {
        self.set_active_model_with_close(model_id, true);
    }

    pub(super) fn set_active_model_with_close(&mut self, model_id: &str, close_picker: bool) {
        let limit = self.known_model_context_limit(model_id);
        let model_owned = model_id.to_string();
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
        self.update_active_thread(|t| t.reasoning_effort = effort);
    }

    pub fn cycle_reasoning_effort(&mut self) {
        self.update_active_thread(|t| t.reasoning_effort = t.reasoning_effort.next());
    }

    pub fn toggle_workspace_strategy(&mut self) {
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

    /// Returns `true` once the active conversation has started (has at least one timeline item),
    /// locking its environment, project, branch, and worktree binding against mid-session switches.
    #[must_use]
    pub fn is_active_thread_workspace_locked(&self) -> bool {
        !self.active_timeline().is_empty()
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
            self.push_toast(
                ToastLevel::Success,
                match self.active_locale() {
                    crate::i18n::Locale::EnUs => format!("Created project `{display_name}`"),
                    crate::i18n::Locale::ZhCn => format!("已创建项目「{display_name}」"),
                },
                Some(format!("{host}:{remote_path}")),
            );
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
        self.push_toast(
            ToastLevel::Success,
            match self.active_locale() {
                crate::i18n::Locale::EnUs => format!("Created project `{display_name}`"),
                crate::i18n::Locale::ZhCn => format!("已创建项目「{display_name}」"),
            },
            Some(root_str),
        );
        Ok(proj_id)
    }

    pub fn set_show_developer_tools(&mut self, enabled: bool) {
        self.config.show_developer_tools = enabled;
        if !enabled && self.right_dock_tab == RightDockTab::DevPanel {
            self.right_dock_open = false;
        }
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

    pub fn toggle_terminal_drawer(&mut self) {
        let leaving_review = std::mem::take(&mut self.diff_review_expanded)
            || std::mem::take(&mut self.blackboard_expanded);
        self.terminal_open = leaving_review || !self.terminal_open;
    }

    pub fn toggle_right_dock(&mut self, tab: RightDockTab) {
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        if self.right_dock_open && self.right_dock_tab == tab {
            self.right_dock_open = false;
        } else {
            self.right_dock_open = true;
            self.right_dock_tab = tab;
            if tab == RightDockTab::Blackboard {
                self.blackboard_ui.clear_unread();
                self.blackboard_ui.invalidate();
            }
        }
    }

    pub fn toggle_thinking_expanded(&mut self, item_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AssistantTurn {
                    id,
                    thinking,
                    segments,
                    ..
                } = item
                    && id == item_id
                {
                    if let Some(tb) = thinking.as_mut() {
                        tb.expanded = !tb.expanded;
                    }
                    for seg in segments.iter_mut() {
                        if let TurnSegment::Thinking(tb) = seg {
                            tb.expanded = !tb.expanded;
                        }
                    }
                }
            }
        }
    }

    pub fn toggle_thinking_segment_expanded(&mut self, turn_id: &str, seg_idx: usize) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AssistantTurn {
                    id,
                    thinking,
                    segments,
                    ..
                } = item
                    && id == turn_id
                {
                    if let Some(TurnSegment::Thinking(tb)) = segments.get_mut(seg_idx) {
                        tb.expanded = !tb.expanded;
                        if let Some(top) = thinking.as_mut() {
                            top.expanded = tb.expanded;
                        }
                    } else if let Some(tb) = thinking.as_mut() {
                        tb.expanded = !tb.expanded;
                    }
                }
            }
        }
    }

    pub fn toggle_handoff_expanded(&mut self, item_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::SessionHandoff { id, expanded, .. } = item
                    && id == item_id
                {
                    *expanded = !*expanded;
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
    }

    pub fn toggle_compaction_card_expanded(&mut self, item_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items.iter_mut() {
                if let TimelineItem::ContextCompaction { id, expanded, .. } = item
                    && id == item_id
                {
                    *expanded = !*expanded;
                }
            }
            let _ = self.db.replace_thread_timeline(&tid, items);
        }
    }

    pub fn toggle_work_log_collapsed(&mut self, turn_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AssistantTurn {
                    id,
                    work_log_collapsed,
                    segments,
                    ..
                } = item
                    && id == turn_id
                {
                    *work_log_collapsed = !*work_log_collapsed;
                    for seg in segments.iter_mut() {
                        if let TurnSegment::ToolGroup { collapsed, .. } = seg {
                            *collapsed = *work_log_collapsed;
                        }
                    }
                }
            }
        }
    }

    pub fn toggle_tool_group_collapsed(&mut self, turn_id: &str, group_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AssistantTurn {
                    id,
                    work_log_collapsed,
                    segments,
                    ..
                } = item
                    && id == turn_id
                {
                    let mut toggled = false;
                    for seg in segments.iter_mut() {
                        if let TurnSegment::ToolGroup {
                            id: gid,
                            collapsed,
                            ..
                        } = seg
                            && gid == group_id
                        {
                            *collapsed = !*collapsed;
                            toggled = true;
                        }
                    }
                    if !toggled {
                        *work_log_collapsed = !*work_log_collapsed;
                    }
                }
            }
        }
    }

    pub fn toggle_work_log_entry_expanded(&mut self, turn_id: &str, entry_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AssistantTurn { id, work_log, .. } = item
                    && id == turn_id
                {
                    for entry in work_log {
                        if entry.id == entry_id {
                            entry.expanded = !entry.expanded;
                        }
                    }
                }
            }
        }
    }

    pub fn resolve_approval(&mut self, card_id: &str, decision: ApprovalDecision) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ApprovalCard { id, resolution, .. } = item
                    && id == card_id
                {
                    *resolution = Some(decision);
                }
            }
        }
        let next_status = match decision {
            ApprovalDecision::Deny => SessionStatus::Idle,
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowSession => {
                SessionStatus::Completed
            }
        };
        if let Some(bridge) = &self.active_harness_bridge {
            let approved = !matches!(decision, ApprovalDecision::Deny);
            let _ = bridge.resolve_hitl(card_id, approved, Some(decision.label().to_owned()));
        }
        self.set_active_status(next_status);
        self.push_toast(
            match decision {
                ApprovalDecision::Deny => ToastLevel::Warning,
                _ => ToastLevel::Success,
            },
            format!("Approval: {}", decision.label()),
            None,
        );
    }

    pub fn toggle_ask_user_option(&mut self, card_id: &str, option_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AskUserCard {
                    id,
                    multi_select,
                    selected_ids,
                    submitted,
                    ..
                } = item
                    && id == card_id
                    && !*submitted
                {
                    if *multi_select {
                        if let Some(pos) = selected_ids.iter().position(|x| x == option_id) {
                            selected_ids.remove(pos);
                        } else {
                            selected_ids.push(option_id.to_string());
                        }
                    } else {
                        selected_ids.clear();
                        selected_ids.push(option_id.to_string());
                    }
                }
            }
        }
    }

    pub fn submit_ask_user(&mut self, card_id: &str) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::AskUserCard { id, submitted, .. } = item
                    && id == card_id
                {
                    *submitted = true;
                }
            }
        }
        self.set_active_status(SessionStatus::Completed);
        self.push_toast(ToastLevel::Success, "Submitted answer to agent", None);
    }

    pub fn resolve_plan(&mut self, card_id: &str, approve: bool) {
        if let Some(tid) = self.active_thread_id.clone()
            && let Some(items) = self.timelines.get_mut(&tid)
        {
            for item in items {
                if let TimelineItem::ProposedPlanCard {
                    id, status, steps, ..
                } = item
                    && id == card_id
                {
                    if approve {
                        *status = PlanStatus::Approved;
                        for step in steps {
                            step.completed = true;
                        }
                    } else {
                        *status = PlanStatus::Rejected;
                    }
                }
            }
        }
        if approve {
            self.set_active_work_mode(WorkMode::Act);
            self.set_active_status(SessionStatus::Completed);
            self.push_toast(
                ToastLevel::Success,
                "Plan approved — switched to Act mode",
                None,
            );
        } else {
            self.set_active_status(SessionStatus::Idle);
            self.push_toast(ToastLevel::Info, "Requested plan revision", None);
        }
    }

    /// Forks the active thread up through `item_id` into a brand-new branch thread and switches to it.
    pub fn fork_thread_at_item(&mut self, item_id: &str) -> Option<String> {
        let src_tid = self.active_thread_id.clone()?;
        let src_thread = self.threads.iter().find(|t| t.id == src_tid)?.clone();
        let src_items = self.timelines.get(&src_tid)?.clone();
        let cut_idx = src_items.iter().position(|item| item.id() == item_id)?;
        let forked_items = src_items[..=cut_idx].to_vec();
        let new_tid = format!("th-fork-{}", &Uuid::new_v4().to_string()[..8]);
        let title = if src_thread.title.starts_with("Fork · ") {
            src_thread.title.clone()
        } else {
            format!("Fork · {}", src_thread.title)
        };
        let mut forked = src_thread;
        forked.id = new_tid.clone();
        forked.title = title;
        forked.status = SessionStatus::Idle;
        forked.pinned = false;
        forked.pinned_at_ms = 0;
        forked.archived = false;
        forked.archived_at_ms = 0;
        forked.unread = false;
        forked.updated_at = local_hhmm_now();
        let now_ms = Utc::now().timestamp_millis();
        forked.created_at_ms = now_ms;
        forked.last_activity_ms = now_ms;

        let parent_backend = self.thread_agent_backend(&src_tid);
        forked.agent_backend = parent_backend;
        let _ = self.db.upsert_thread(&forked);
        self.threads.insert(0, forked);
        self.timelines.insert(new_tid.clone(), forked_items);
        self.thread_backends.insert(new_tid.clone(), parent_backend);
        self.select_thread(&new_tid);
        self.push_toast(
            ToastLevel::Success,
            "Forked thread",
            Some("Branched conversation from selected reply".to_owned()),
        );
        Some(new_tid)
    }

    /// Returns true if the currently active thread already contains conversation messages.
    #[must_use]
    pub fn active_thread_has_messages(&self) -> bool {
        self.active_timeline().iter().any(|item| {
            matches!(
                item,
                TimelineItem::UserMessage { .. }
                    | TimelineItem::SessionHandoff { .. }
                    | TimelineItem::AssistantTurn { .. }
            )
        })
    }

    /// Requests switching execution agent to `target`.
    /// - If the active thread is empty (no messages yet), switches immediately and returns `true`.
    /// - If the active thread already has conversation messages, does NOT mutate the active session's
    ///   agent; instead populates `pending_agent_switch` so the UI opens the secondary confirmation
    ///   dialog explaining that switching starts a new session with auto-compressed context.
    pub fn request_agent_backend_switch(&mut self, target: AgentBackend) -> bool {
        if target == self.active_agent_backend {
            self.pending_agent_switch = None;
            return true;
        }
        if !self.active_thread_has_messages() {
            self.active_agent_backend = target;
            if let Some(tid) = self.active_thread_id.clone() {
                self.set_thread_agent_backend(&tid, target);
                let resolved_model = self.effective_turn_model_id(&tid, target);
                if let Some(t) = self.threads.iter_mut().find(|t| t.id == tid)
                    && t.model_id != resolved_model
                {
                    t.model_id = resolved_model;
                    let _ = self.db.upsert_thread(t);
                }
            }
            if target != AgentBackend::Native {
                self.model_picker_provider = None;
                self.sync_active_thread_model_for_acp(target);
            } else {
                self.reconcile_active_reasoning_effort();
            }
            self.pending_agent_switch = None;
            self.push_toast(
                ToastLevel::Info,
                format!("Agent -> {}", target.display_name()),
                None,
            );
            return true;
        }

        let Some(src_tid) = self.active_thread_id.clone() else {
            self.active_agent_backend = target;
            if target != AgentBackend::Native {
                self.model_picker_provider = None;
                self.sync_active_thread_model_for_acp(target);
            }
            return true;
        };
        let src_title = self
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "Current session".to_owned());
        let timeline = self.active_timeline();
        let mut message_count = 0usize;
        let mut turn_count = 0usize;
        for item in timeline {
            match item {
                TimelineItem::UserMessage { .. } => {
                    message_count += 1;
                    turn_count += 1;
                }
                TimelineItem::AssistantTurn { .. } => {
                    message_count += 1;
                }
                _ => {}
            }
        }
        let preview_summary =
            self.build_session_handoff_prompt(&src_tid, self.active_agent_backend, target);
        self.pending_agent_switch = Some(PendingAgentSwitch {
            from_backend: self.active_agent_backend,
            to_backend: target,
            source_thread_id: src_tid,
            source_title: src_title,
            message_count,
            turn_count,
            preview_summary,
        });
        false
    }
}
