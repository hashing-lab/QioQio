use super::*;

impl DesktopStore {
    /// Atomically exchanges draft attachments whenever navigation changes the target session.
    fn switch_composer_thread(&mut self, next: Option<ThreadId>) {
        if self.active_thread_id == next {
            return;
        }
        self.children.selected = None;
        self.selected_room_inspector = None;
        self.child_review_expanded = false;
        self.room_member_modal = None;
        self.room_next_isolation = RoomTaskIsolation::Shared;
        if matches!(self.diff_scope, DiffScope::TaskWorktree { .. }) {
            self.diff_scope = DiffScope::Uncommitted;
        }
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.fact_cloud_expanded = false;
        self.research_expanded = false;
        self.web_expanded = false;
        self.blackboard_ui.reset_thread_transient();
        self.research_ui.reset_thread_transient();
        self.focused_event_id = None;
        let prev = std::mem::replace(&mut self.active_thread_id, next.clone());
        self.restore_thread_dock();
        self.file_tree_search.clear();
        self.close_thread_search(true);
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
        self.select_thread_inner(thread_id, true);
    }

    fn select_thread_inner(&mut self, thread_id: &str, record_history: bool) {
        if self.threads.iter().any(|t| t.id == thread_id) {
            self.review_line = None;
            self.switch_composer_thread(Some(thread_id.to_string()));
            self.primary_mode = PrimaryMode::Workspace;
            self.page_nav_stack.clear();
            if record_history
                && self.nav_history.get(self.nav_index).map(String::as_str) != Some(thread_id)
            {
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
            if !self.config.use_in_memory_db && self.workspace_storage_error.is_none() {
                self.reconcile_thread_projection_from_runtime(thread_id);
                self.sync_cli_todos_if_empty(thread_id);
                self.sync_session_live_views_if_changed(thread_id);
            }
            self.prune_expired_auto_live_views(Utc::now().timestamp_millis());
            self.summary_expand.quick_add_target = None;
            self.close_workspace_shelf_popovers();
            self.sync_draft_execution_location_from_active_thread();
            if self.is_active_thread_no_project() {
                let _ = DesktopConfig::ensure_session_scratch_dir(thread_id);
            }
            self.active_agent_backend = self.thread_agent_backend(thread_id);
            self.file_tree_focus_dir = None;
            self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
            self.focused_timeline_item_id = None;
            self.active_timeline_dot_idx = None;
            self.focused_outline_anchor_key = None;
            self.active_outline_heading_idx = None;
            self.timeline_scrolled_up = false;
            self.pending_scroll_to_bottom = true;
            self.pending_restore_scroll_y = None;
            self.sync_terminal_cwd_to_active_project();
            if !self.is_asset_showcase_active()
                && self.assets.scope != qioqio_assets::AssetScope::Global
            {
                self.reset_assets_transient_selection();
            }
            self.refresh_local_skills();
            self.refresh_fact_cloud_snapshot();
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
        self.speech_popover_open = false;
        self.branch_switcher_open = false;
        self.branch_create_mode = false;
        self.project_switcher_open = false;
        self.env_switcher_open = false;
        self.env_ssh_submenu_open = false;
        self.room_member_modal = None;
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
        self.speech_popover_open = false;
        self.branch_switcher_open = false;
        self.branch_create_mode = false;
        self.project_switcher_open = false;
        self.env_switcher_open = false;
        self.env_ssh_submenu_open = false;
        self.room_member_modal = None;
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

    /// Returns the effective local on-disk working directory for `thread_id`:
    /// - For `"No Project"` (`NO_PROJECT_ID`) local sessions: isolated per-session directory
    ///   `~/.qioqio/workspaces/<thread_id>/`.
    /// - For isolated Git Worktree sessions: the existing linked worktree path.
    /// - For local projects: the tilde-expanded existing project root directory
    ///   (returns `None` for remote SSH projects or non-existent mock/preset paths).
    #[must_use]
    pub fn workdir_for_thread(&self, thread_id: &str) -> Option<PathBuf> {
        let thread = self.threads.iter().find(|t| t.id == thread_id)?;
        if thread.project_id == NO_PROJECT_ID {
            if self.draft_execution_location == ExecutionLocationKind::RemoteSsh {
                return None;
            }
            return Some(DesktopConfig::session_scratch_dir(&thread.id));
        }
        let project = self.projects.iter().find(|p| p.id == thread.project_id)?;
        if project.is_remote() {
            return None;
        }
        let project_root = resolve_existing_dir(&project.root_path);
        if let WorkspaceStrategy::Worktree { path, .. } = &thread.workspace_strategy {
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

    /// Returns the effective local on-disk working directory for the active thread (or active
    /// project when no thread is selected yet).
    #[must_use]
    pub fn active_workdir(&self) -> Option<PathBuf> {
        if let Some(tid) = self.active_thread_id.as_deref() {
            return self.workdir_for_thread(tid);
        }
        let project = self.active_project()?;
        if project.is_remote() {
            return None;
        }
        resolve_existing_dir(&project.root_path)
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
        if let Some((host, remote_wd)) = self.active_remote_ssh_target() {
            if let Some(term) = self.terminals.get_mut(self.active_terminal_idx)
                && !term.has_live_pty()
            {
                term.remote_host = Some(host.clone());
                term.cwd = remote_wd;
                term.title = format!("ssh:{host}");
            }
            return;
        }
        if let Some(dir) = self.active_workdir()
            && let Some(term) = self.terminals.get_mut(self.active_terminal_idx)
            && !term.has_live_pty()
        {
            term.remote_host = None;
            if term.title.starts_with("ssh:") {
                term.title = default_shell_name();
            }
            let dir_str = dir.display().to_string();
            if term.cwd != dir_str {
                term.set_cwd(dir_str);
            }
        }
    }

    pub fn apply_git_snapshot(&mut self, thread_id: &str, snap: WorkspaceGitSnapshot) {
        self.apply_git_snapshot_with_scope(thread_id, snap, false);
    }

    pub fn apply_git_snapshot_with_scope(
        &mut self,
        thread_id: &str,
        snap: WorkspaceGitSnapshot,
        is_task_worktree: bool,
    ) {
        if !snap.is_git_repo {
            return;
        }
        if !is_task_worktree {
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
                self.select_thread_inner(&id, false);
            }
        }
    }

    pub fn navigate_forward(&mut self) {
        if self.nav_index + 1 < self.nav_history.len() {
            self.nav_index += 1;
            if let Some(id) = self.nav_history.get(self.nav_index).cloned() {
                self.select_thread_inner(&id, false);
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
                module_option_overrides: crate::domain::read_project_profile_module_option_overrides(&canonical),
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

    fn reconciled_default_reasoning_effort(
        &self,
        backend: AgentBackend,
        model_id: &str,
    ) -> ReasoningEffort {
        let desired = self.config.default_reasoning_effort;
        let opts = self
            .acp_config_options
            .get(&backend)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Some(support) = supported_reasoning_efforts(backend, model_id, opts)
            && !support.levels.contains(&desired)
        {
            return support.default;
        }
        desired
    }

    /// Creates a standalone general chat session (not attached to any fixed project), allocating a
    /// clean per-session directory under `~/.qioqio/workspaces/<thread_id>/` and inheriting the
    /// user's remembered agent, model, reasoning effort, and work mode.
    pub fn create_standalone_thread(&mut self) -> ThreadId {
        self.ensure_no_project_sentinel();
        self.primary_mode = PrimaryMode::Workspace;
        self.recent_group_open = true;
        if self
            .sidebar_project_filter
            .as_deref()
            .is_some_and(|pid| pid != NO_PROJECT_ID)
        {
            self.sidebar_project_filter = None;
        }
        self.draft_execution_location = ExecutionLocationKind::Local;
        self.draft_remote_host = None;
        let id = self.create_thread(Some(NO_PROJECT_ID.to_owned()), None);
        let _ = DesktopConfig::ensure_session_scratch_dir(&id);
        self.git_branches.clear();
        self.git_worktrees.clear();
        self.sync_terminal_cwd_to_active_project();
        id
    }

    pub fn create_thread(&mut self, project_id: Option<String>, title: Option<String>) -> ThreadId {
        let is_draft_request = title.as_deref().is_none_or(Self::is_default_draft_title);
        let initial_backend = self.config.default_agent_backend;
        let initial_model_id = self.preferred_model_for_backend(initial_backend);
        let initial_limit = self.known_model_context_limit(&initial_model_id);
        let initial_work_mode = self.config.default_work_mode;
        let initial_effort =
            self.reconciled_default_reasoning_effort(initial_backend, &initial_model_id);

        if is_draft_request
            && let Some(existing_id) = self
                .threads
                .iter()
                .find(|t| self.is_empty_draft_thread(t))
                .map(|t| t.id.clone())
        {
            let target_proj_id = project_id.clone();
            let target_is_no_project = target_proj_id.as_deref() == Some(NO_PROJECT_ID);
            if target_is_no_project {
                self.ensure_no_project_sentinel();
                let _ = DesktopConfig::ensure_session_scratch_dir(&existing_id);
            }
            if let Some(t) = self.threads.iter_mut().find(|t| t.id == existing_id) {
                if let Some(pid) = target_proj_id
                    && t.project_id != pid
                {
                    t.project_id = pid;
                    t.workspace_strategy = WorkspaceStrategy::Local;
                    t.diff_added = 0;
                    t.diff_removed = 0;
                }
                t.title = "New thread".to_string();
                t.title_source = ThreadTitleSource::Provisional;
                t.agent_backend = initial_backend;
                t.model_id = initial_model_id;
                t.context_limit_tokens = initial_limit;
                t.work_mode = initial_work_mode;
                t.reasoning_effort = initial_effort;
                t.updated_at = "just now".to_string();
                t.last_activity_ms = Utc::now().timestamp_millis();
                let proj_to_expand = t.project_id.clone();
                let _ = self.db.upsert_thread(t);
                if let Some(proj) = self.projects.iter_mut().find(|p| p.id == proj_to_expand) {
                    proj.collapsed = false;
                }
            }
            self.thread_backends.insert(existing_id.clone(), initial_backend);
            if target_is_no_project {
                self.draft_execution_location = ExecutionLocationKind::Local;
                self.draft_remote_host = None;
                self.git_branches.clear();
                self.git_worktrees.clear();
            }
            self.schedule_guided_threads.remove(&existing_id);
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
        let resolved_title = title.unwrap_or_else(|| "New thread".to_string());
        let title_source = if is_draft_request {
            ThreadTitleSource::Provisional
        } else {
            ThreadTitleSource::UserLocked
        };
        let thread = Thread {
            id: id.clone(),
            project_id: proj_id,
            title: resolved_title,
            title_source,
            pinned: false,
            status: SessionStatus::Idle,
            work_mode: initial_work_mode,
            workspace_strategy: WorkspaceStrategy::Local,
            model_id: initial_model_id,
            agent_backend: initial_backend,
            reasoning_effort: initial_effort,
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
            module_option_overrides: Default::default(),
            scenario_id: std::mem::replace(&mut self.draft_research_tier, ResearchTier::Off)
                .scenario_id()
                .map(str::to_owned),
            room_config: None,
            synced_event_head_id: None,
            resume_pending: false,
        };
        let _ = self.db.upsert_thread(&thread);
        if let Some(proj) = self.projects.iter_mut().find(|p| p.id == thread.project_id) {
            proj.collapsed = false;
        }
        self.threads.insert(0, thread);
        self.timelines.insert(id.clone(), Vec::new());
        self.diffs.insert(id.clone(), Vec::new());
        self.thread_backends.insert(id.clone(), initial_backend);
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
        self.archive_thread_with_feedback(thread_id, false);
    }

    pub(crate) fn archive_threads(&mut self, ids: &[ThreadId]) {
        if let [id] = ids {
            self.archive_thread(id);
            return;
        }
        for id in ids {
            self.archive_thread_with_feedback(id, false);
        }
        if !ids.is_empty() {
            let count = ids.len();
            let title = match self.active_locale() {
                crate::i18n::Locale::EnUs => format!("Archived {count} conversations"),
                crate::i18n::Locale::ZhCn => format!("已归档 {count} 条会话"),
            };
            self.push_toast(ToastLevel::Info, title, None);
        }
    }

    fn archive_thread_with_feedback(&mut self, thread_id: &str, feedback: bool) {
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
        if self.has_live_room_session(thread_id) {
            self.teardown_room_thread_runtime(thread_id);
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
        if !feedback {
            return;
        }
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
        self.children.forget(thread_id);
        self.forget_thread_dock(thread_id);
        self.close_web_tabs_for_thread(thread_id);
        self.delete_live_views_for_thread(thread_id);
        self.teardown_room_thread_runtime(thread_id);
        self.local_session_status.remove(thread_id);
        self.thread_context_breakdown.remove(thread_id);
        self.thread_acp_context_window.remove(thread_id);
        self.local_blackboard.remove(thread_id);
        self.local_background_jobs.remove(thread_id);
        self.background_job_outputs
            .retain(|(owner, _), _| owner != thread_id);
        self.local_approvals.retain(|_, (owner, _)| owner != thread_id);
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
        self.schedule_guided_threads.remove(thread_id);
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
        self.remove_project_returning_threads(project_id).map(|_| ())
    }

    /// Removes a project and its sessions cleanly, returning the deleted thread IDs so callers
    /// can pause/unbind any linked schedules.
    pub fn remove_project_returning_threads(
        &mut self,
        project_id: &str,
    ) -> Result<Vec<ThreadId>, String> {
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
        for tid in &removed_ids {
            self.delete_thread(tid);
        }
        self.projects.retain(|p| p.id != project_id);
        if self.sidebar_project_filter.as_deref() == Some(project_id) {
            self.sidebar_project_filter = None;
        }
        if self.inactive_sidebar.project.as_deref() == Some(project_id) {
            self.inactive_sidebar.project = None;
        }
        if self.modules_selected_project_id.as_deref() == Some(project_id) {
            self.modules_selected_project_id = None;
        }
        let had_readme_notice = self
            .config
            .readme_notice_projects
            .iter()
            .any(|id| id == project_id);
        if had_readme_notice {
            self.config
                .readme_notice_projects
                .retain(|id| id != project_id);
            self.save_config();
        }
        self.schedule_notices.remove_project_baseline(project_id);
        let _ = self.db.delete_project(project_id);
        self.refresh_db_stats();
        Ok(removed_ids)
    }

    pub(super) fn update_active_thread(&mut self, f: impl FnOnce(&mut Thread)) {
        if let Some(id) = self.active_thread_id.as_deref()
            && let Some(t) = self.threads.iter_mut().find(|t| t.id == id)
        {
            f(t);
            let _ = self.db.upsert_thread(t);
        }
    }


}

mod workspace_and_preferences;

mod timeline_items;
