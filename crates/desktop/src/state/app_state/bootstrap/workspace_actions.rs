use super::*;

impl DesktopStore {
    /// Counts all currently pending approvals across both Harness tool HITL cards and Gateway
    /// capability approvals (preserving their distinct execution semantics).
    pub fn pending_approvals_count(&self) -> usize {
        let harness_pending: usize = self
            .timelines
            .values()
            .flat_map(|items| items.iter())
            .filter(|item| {
                matches!(
                    item,
                    TimelineItem::ApprovalCard {
                        resolution: None,
                        ..
                    }
                )
            })
            .count();
        harness_pending + self.live_gateway_approvals.len()
    }

    /// Returns `true` when the currently active thread has an unresolved `ApprovalCard` docked
    /// above its composer.
    pub fn has_active_pending_approval(&self) -> bool {
        self.active_timeline().iter().any(|item| {
            matches!(
                item,
                TimelineItem::ApprovalCard {
                    resolution: None,
                    ..
                }
            )
        })
    }

    /// Counts pending approvals/questions that are NOT visible in the currently active thread's
    /// inline `pending-dock`: background threads awaiting approval/input plus Gateway capability
    /// approvals. Drives the top-right header jump button (never opens a drawer).
    pub fn offscreen_pending_approvals_count(&self) -> usize {
        let active_tid = (self.primary_mode == PrimaryMode::Workspace)
            .then_some(self.active_thread_id.as_deref())
            .flatten();
        let background_threads: usize = self
            .timelines
            .iter()
            .filter(|(tid, _)| active_tid != Some(tid.as_str()))
            .flat_map(|(_, items)| items.iter())
            .filter(|item| {
                matches!(
                    item,
                    TimelineItem::ApprovalCard {
                        resolution: None,
                        ..
                    } | TimelineItem::AskUserCard {
                        submitted: false,
                        ..
                    }
                )
            })
            .count();
        background_threads + self.live_gateway_approvals.len()
    }

    /// Jumps directly to the next background thread awaiting approval/input, or to
    /// `Settings -> Gateway` when only Gateway capability approvals are pending.
    pub fn jump_to_next_offscreen_approval(&mut self) -> bool {
        let active_tid = (self.primary_mode == PrimaryMode::Workspace)
            .then_some(self.active_thread_id.as_deref())
            .flatten()
            .map(str::to_owned);
        let next_tid = self
            .threads
            .iter()
            .map(|t| &t.id)
            .find(|tid| {
                active_tid.as_deref() != Some(tid.as_str())
                    && self.timelines.get(*tid).is_some_and(|items| {
                        items.iter().any(|item| {
                            matches!(
                                item,
                                TimelineItem::ApprovalCard {
                                    resolution: None,
                                    ..
                                } | TimelineItem::AskUserCard {
                                    submitted: false,
                                    ..
                                }
                            )
                        })
                    })
            })
            .cloned()
            .or_else(|| {
                self.timelines.iter().find_map(|(tid, items)| {
                    (active_tid.as_deref() != Some(tid.as_str())
                        && items.iter().any(|item| {
                            matches!(
                                item,
                                TimelineItem::ApprovalCard {
                                    resolution: None,
                                    ..
                                } | TimelineItem::AskUserCard {
                                    submitted: false,
                                    ..
                                }
                            )
                        }))
                    .then(|| tid.clone())
                })
            });
        if let Some(tid) = next_tid {
            self.primary_mode = PrimaryMode::Workspace;
            self.select_thread(&tid);
            return true;
        }
        if !self.live_gateway_approvals.is_empty() {
            self.primary_mode = PrimaryMode::Settings;
            self.settings_tab = SettingsTab::Gateway;
            return true;
        }
        false
    }

    /// Collects pending Harness tool HITL items
    /// `(thread_id, card_id, tier, tool_name, target, command_preview, reason)`.
    pub fn pending_harness_approvals(
        &self,
    ) -> Vec<(ThreadId, String, ApprovalTier, String, String, String, String)> {
        let mut out = Vec::new();
        for (tid, items) in &self.timelines {
            for item in items {
                if let TimelineItem::ApprovalCard {
                    id,
                    tier,
                    tool_name,
                    target,
                    preview,
                    reason,
                    resolution: None,
                    ..
                } = item
                {
                    out.push((
                        tid.clone(),
                        id.clone(),
                        *tier,
                        tool_name.clone(),
                        target.clone(),
                        preview.clone(),
                        reason.clone(),
                    ));
                }
            }
        }
        out
    }

    /// Collects resolved Harness tool HITL items for the Settings approval audit history.
    pub fn resolved_harness_approvals(
        &self,
    ) -> Vec<(ThreadId, String, ApprovalTier, String, String, ApprovalDecision)> {
        let mut out = Vec::new();
        for (tid, items) in &self.timelines {
            for item in items {
                if let TimelineItem::ApprovalCard {
                    id,
                    tier,
                    tool_name,
                    preview,
                    resolution: Some(decision),
                    ..
                } = item
                {
                    out.push((
                        tid.clone(),
                        id.clone(),
                        *tier,
                        tool_name.clone(),
                        preview.clone(),
                        *decision,
                    ));
                }
            }
        }
        out
    }

    pub fn active_thread(&self) -> Option<&Thread> {
        let id = self.active_thread_id.as_ref()?;
        self.threads.iter().find(|t| &t.id == id)
    }

    pub fn active_thread_mut(&mut self) -> Option<&mut Thread> {
        let id = self.active_thread_id.clone()?;
        self.threads.iter_mut().find(|t| t.id == id)
    }

    pub fn active_project(&self) -> Option<&Project> {
        let thread = self.active_thread()?;
        self.projects
            .iter()
            .find(|p| p.id == thread.project_id && !p.is_no_project_sentinel())
    }

    /// Iterates over all user-facing projects, excluding the internal `NO_PROJECT_ID` sentinel.
    pub fn user_projects(&self) -> impl Iterator<Item = &Project> {
        self.projects.iter().filter(|p| !p.is_no_project_sentinel())
    }

    /// Returns `true` when the active thread is working without a project (`NO_PROJECT_ID`).
    #[must_use]
    pub fn is_active_thread_no_project(&self) -> bool {
        self.active_thread()
            .is_some_and(|t| t.project_id == NO_PROJECT_ID)
    }

    /// Ensures the hidden `NO_PROJECT_ID` sentinel project row exists in memory and SQLite so
    /// project-free threads satisfy the `threads.project_id` foreign-key constraint cleanly.
    pub fn ensure_no_project_sentinel(&mut self) {
        if !self.projects.iter().any(Project::is_no_project_sentinel) {
            let sentinel = Project::no_project_sentinel();
            let _ = self.db.upsert_project(&sentinel);
            self.projects.push(sentinel);
        }
    }

    pub fn active_timeline(&self) -> &[TimelineItem] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.timelines.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn active_diffs(&self) -> &[DiffFile] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.diffs.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn active_queued(&self) -> &[QueuedMessage] {
        self.active_thread_id
            .as_ref()
            .and_then(|id| self.queued_messages.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn current_snapshot(&self) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            projects: self.projects.clone(),
            threads: self.threads.clone(),
            active_thread_id: self.active_thread_id.clone(),
            timelines: self.timelines.clone(),
            diffs: self.diffs.clone(),
            queued_messages: self.queued_messages.clone(),
            open_diff_panel: self.right_dock_open && self.right_dock_tab == RightDockTab::Diff,
            open_terminal: self.terminal_open,
        }
    }

    /// Reads the local `qioqiod` hosted-session discovery snapshot (`qioqiod-sessions.json`)
    /// into `discovered_sessions` without blocking on network IO.
    pub fn refresh_discovered_sessions(&mut self) -> usize {
        let path = self.config.resolve_session_registry_path();
        if !path.exists() {
            self.discovered_sessions.clear();
            self.discovered_sessions_error = None;
            return 0;
        }
        match qioqio_daemon::HostedSessionsSnapshot::read_from_path(&path) {
            Ok(snapshot) => {
                self.discovered_sessions = snapshot.sessions;
                self.discovered_sessions_error = None;
                self.discovered_sessions.len()
            }
            Err(err) => {
                self.discovered_sessions.clear();
                self.discovered_sessions_error = Some(err.to_string());
                0
            }
        }
    }

    /// Selects or creates a dedicated thread bound to a live `qioqiod`-hosted Harness session.
    pub fn ensure_live_session_thread(&mut self, session_id: &str) -> ThreadId {
        let title = format!("Live · {session_id}");
        if let Some(existing) = self
            .threads
            .iter()
            .find(|t| t.title == title)
            .map(|t| t.id.clone())
        {
            self.select_thread(&existing);
            return existing;
        }
        self.create_thread(None, Some(title))
    }

    pub fn refresh_db_stats(&mut self) {
        if let Ok(stats) = self.db.stats() {
            self.last_db_stats = stats;
        }
    }

    pub fn push_toast(&mut self, level: ToastLevel, title: impl Into<String>, detail: Option<String>) {
        let id = Uuid::new_v4().to_string();
        let title_s = title.into();
        tracing::info!(?level, title = %title_s, "toast notification");
        // Coalesce repeated toasts: exact match for Error (never hide distinct failures),
        // and same `(level, title)` for non-Error toasts so rapid status bursts update in place.
        if let Some(pos) = self.toasts.iter().position(|t| {
            t.level == level
                && t.title == title_s
                && (level != ToastLevel::Error || t.detail == detail)
        }) {
            let mut existing = self.toasts.remove(pos);
            existing.repeat_count = existing.repeat_count.saturating_add(1);
            existing.detail = detail;
            existing.id = id;
            self.toasts.push(existing);
            return;
        }
        self.toasts.push(ToastMessage {
            id,
            level,
            title: title_s,
            detail,
            repeat_count: 1,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn dismiss_toast(&mut self, id: &str) {
        self.toasts.retain(|t| t.id != id);
    }

    pub fn clear_toasts(&mut self) {
        self.toasts.clear();
    }

    pub fn apply_preset(&mut self, preset: PresetId) {
        self.sim_generation += 1;
        self.sim_paused = false;
        self.current_preset = preset;
        let snap = build_preset_snapshot(preset);
        let _ = self.db.seed_snapshot(&snap);
        self.projects = snap.projects;
        self.threads = snap.threads;
        self.active_thread_id = snap.active_thread_id;
        self.clear_composer_drafts();
        self.timelines = snap.timelines;
        self.diffs = snap.diffs;
        self.queued_messages = snap.queued_messages;
        self.thread_backends = self
            .threads
            .iter()
            .map(|t| (t.id.clone(), t.agent_backend))
            .collect();
        self.active_agent_backend = self
            .active_thread_id
            .as_deref()
            .map(|tid| self.thread_agent_backend(tid))
            .unwrap_or_default();
        if snap.open_diff_panel {
            self.right_dock_open = true;
            self.right_dock_tab = RightDockTab::Diff;
        }
        if snap.open_terminal {
            self.terminal_open = true;
        }
        self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
        self.focused_timeline_item_id = None;
        self.active_timeline_dot_idx = None;
        self.focused_outline_anchor_key = None;
        self.active_outline_heading_idx = None;
        self.timeline_scrolled_up = false;
        self.pending_scroll_to_bottom = true;
        self.refresh_db_stats();
        tracing::info!(preset = preset.title(), "loaded mock preset");
    }

    /// Loads developer showcase mock data into the workbench (gated behind `QIOQIO_DEV_MOCK=1` in UI).
    pub fn load_mock_showcase(&mut self) {
        self.apply_preset(PresetId::IdleWorkspace);
    }

    /// Resets the workspace back to a clean empty real-user state (zero mock projects/threads/diffs).
    pub fn reset_to_clean_workspace(&mut self) {
        self.sim_generation += 1;
        self.sim_paused = false;
        let empty = WorkspaceSnapshot {
            projects: Vec::new(),
            threads: Vec::new(),
            active_thread_id: None,
            timelines: HashMap::new(),
            diffs: HashMap::new(),
            queued_messages: HashMap::new(),
            open_diff_panel: false,
            open_terminal: false,
        };
        let _ = self.db.seed_snapshot(&empty);
        self.projects.clear();
        self.threads.clear();
        self.active_thread_id = None;
        self.clear_composer_drafts();
        self.timelines.clear();
        self.diffs.clear();
        self.queued_messages.clear();
        self.thread_backends.clear();
        self.active_agent_backend = AgentBackend::Native;
        self.selected_diff_file_id = None;
        self.focused_timeline_item_id = None;
        self.active_timeline_dot_idx = None;
        self.focused_outline_anchor_key = None;
        self.active_outline_heading_idx = None;
        self.timeline_scrolled_up = false;
        self.nav_history.clear();
        self.nav_index = 0;
        self.active_mission_snapshot = None;
        self.cloud_worker_tasks.clear();
        self.mission_alert_keys.clear();
        self.last_mission_control_frame = None;
        self.clear_asset_showcase_overrides();
        self.refresh_db_stats();
    }

    /// Records dynamically discovered ACP `configOptions` for the given executor id (or active backend).
    pub fn record_acp_capabilities(
        &mut self,
        executor_id: &str,
        options: Vec<AcpDynamicConfigOption>,
    ) {
        if options.is_empty() {
            return;
        }
        let lower = executor_id.to_ascii_lowercase();
        let backend = if lower.contains("zcode") {
            AgentBackend::AcpZcode
        } else if lower.contains("codebuddy") || lower.contains("code-buddy") || lower == "cbc" {
            AgentBackend::AcpCodeBuddy
        } else if lower.contains("antigravity") || lower.contains("agy") {
            AgentBackend::AcpAntigravity
        } else if lower.contains("claude") {
            AgentBackend::AcpClaudeCode
        } else if lower.contains("codex") {
            AgentBackend::AcpCodex
        } else if lower.contains("pi") {
            AgentBackend::AcpPi
        } else {
            self.active_agent_backend
        };
        if let Some(existing) = self.acp_config_options.get(&backend) {
            let mut merged = existing.clone();
            for mut incoming in options {
                if let Some(prev) = merged.iter_mut().find(|o| o.id == incoming.id) {
                    for ch in &mut incoming.choices {
                        if ch.meta.is_none()
                            && let Some(prev_ch) = prev
                                .choices
                                .iter()
                                .find(|p| p.value.eq_ignore_ascii_case(&ch.value))
                        {
                            ch.meta = prev_ch.meta.clone();
                        }
                    }
                    *prev = incoming;
                } else {
                    merged.push(incoming);
                }
            }
            self.acp_config_options.insert(backend, merged);
        } else {
            self.acp_config_options.insert(backend, options);
        }
        self.acp_probe_errors.remove(&backend);
        self.sync_active_thread_model_for_acp(backend);
        self.refresh_persisted_thread_context_limits();
        self.reconcile_active_reasoning_effort();
    }

    /// Returns the number of live probed model choices for `backend` (`0` if unprobed).
    pub fn acp_probed_model_count(&self, backend: AgentBackend) -> usize {
        self.acp_config_options
            .get(&backend)
            .and_then(|opts| {
                opts.iter().find(|o| {
                    o.category
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                        || o.id.eq_ignore_ascii_case("model")
                })
            })
            .map_or(0, |opt| opt.choices.len())
    }

    /// Loads a bounded UTF-8 preview for `rel_path` inside the active workspace (for File Tree drawer).
    pub fn open_file_tree_preview(&mut self, rel_path: &str) {
        self.activate_dock_item(crate::state::app_state::right_tabs::DockItem::File(rel_path.to_owned()));
        self.set_dock_file_highlight_lines(rel_path, Vec::new());
    }

    /// Opens a workspace file in preview, preferring source view and scrolling/highlighting when
    /// an explicit line number is targeted.
    pub fn open_file_tree_preview_with_line(&mut self, rel_path: &str, line: Option<usize>) {
        let ranges = line.map(|l| [std::ops::RangeInclusive::new(l, l)]);
        self.open_file_tree_preview_with_lines(
            rel_path,
            ranges.as_ref().map_or(&[][..], |r| r.as_slice()),
        );
    }

    /// Opens a file or directory target (workspace-relative, workspace-absolute, or an explicit
    /// absolute local file path with optional `:line` / `:start-end` suffix) in the right dock.
    ///
    /// Workspace-internal absolute paths are normalized to workspace-relative keys so tabs
    /// deduplicate with File Tree and Markdown clicks. Relative `..` traversal stays rejected.
    pub fn open_path_in_right_dock(&mut self, raw_target: &str) -> bool {
        use std::path::{Component, Path};

        let trimmed = raw_target.trim();
        if trimmed.is_empty()
            || trimmed.contains('\n')
            || trimmed.contains('\r')
            || trimmed.contains("://")
        {
            return false;
        }
        let (path_part, _, line_ranges, _) =
            crate::ui::messages_timeline::path_links::split_optional_line_suffix(trimmed);
        let p = Path::new(path_part);
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return false;
        }

        let canon_root = self.active_workdir().and_then(|r| r.canonicalize().ok());
        if p.is_absolute() {
            let Ok(canon_target) = p.canonicalize() else {
                return false;
            };
            if let Some(ref root) = canon_root
                && canon_target.starts_with(root)
                && let Ok(rel) = canon_target.strip_prefix(root)
            {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if rel_str.is_empty() {
                    return false;
                }
                if canon_target.is_dir() {
                    self.open_directory_in_file_tree(&rel_str);
                    return true;
                }
                if canon_target.is_file() {
                    self.open_file_tree_preview_with_lines(&rel_str, &line_ranges);
                    return true;
                }
                return false;
            }
            if canon_target.is_file() {
                let abs_key = canon_target.to_string_lossy().into_owned();
                self.open_file_tree_preview_with_lines(&abs_key, &line_ranges);
                return true;
            }
            return false;
        }

        let rel_clean = path_part.trim_start_matches("./").trim_end_matches('/');
        if rel_clean.is_empty()
            || !Path::new(rel_clean)
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return false;
        }
        if let Some(ref root) = canon_root
            && let Ok(canon_target) = root.join(rel_clean).canonicalize()
            && canon_target.starts_with(root)
            && let Ok(rel) = canon_target.strip_prefix(root)
        {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if !rel_str.is_empty() {
                if canon_target.is_dir() {
                    self.open_directory_in_file_tree(&rel_str);
                    return true;
                }
                if canon_target.is_file() {
                    self.open_file_tree_preview_with_lines(&rel_str, &line_ranges);
                    return true;
                }
            }
        }
        self.open_file_tree_preview_with_lines(rel_clean, &line_ranges);
        true
    }

    /// Opens a workspace file in preview, expanding preview bounds when needed, switching rich
    /// files to source view, highlighting `line_ranges`, and triggering auto-scroll to the first line.
    pub fn open_file_tree_preview_with_lines(
        &mut self,
        rel_path: &str,
        line_ranges: &[std::ops::RangeInclusive<usize>],
    ) {
        self.activate_dock_item(crate::state::app_state::right_tabs::DockItem::File(
            rel_path.to_owned(),
        ));
        if !line_ranges.is_empty() {
            let max_end = line_ranges.iter().map(|r| *r.end()).max();
            self.load_file_tree_preview_for_line(rel_path, max_end);
            self.set_dock_file_prefers_source(rel_path, true);
        }
        self.set_dock_file_highlight_lines(rel_path, line_ranges.to_vec());
    }

    /// Opens the right-dock Files panel directly focused on directory `rel_dir` (listing its
    /// immediate subdirectories and files cleanly with breadcrumb navigation).
    pub fn open_directory_in_file_tree(&mut self, rel_dir: &str) {
        use std::path::{Component, Path};
        let norm = rel_dir.trim().trim_start_matches("./").trim_end_matches('/');
        if norm.is_empty()
            || !Path::new(norm)
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return;
        }
        let mut prefix = String::new();
        for seg in norm.split('/').filter(|s| !s.is_empty()) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            self.file_tree_expanded_dirs.insert(prefix.clone());
        }
        self.file_tree_search.clear();
        self.file_tree_focus_dir = Some(norm.to_owned());
        self.activate_dock_item(crate::state::app_state::right_tabs::DockItem::Tool(
            RightDockTab::Files,
        ));
    }

    pub(crate) fn load_file_tree_preview(&mut self, rel_path: &str) {
        let max_line = self
            .dock_file_highlight_lines(rel_path)
            .iter()
            .map(|r| *r.end())
            .max();
        self.load_file_tree_preview_for_line(rel_path, max_line);
    }

    pub(crate) fn load_file_tree_preview_for_line(
        &mut self,
        rel_path: &str,
        target_end_line: Option<usize>,
    ) {
        use crate::ui::composer::attachments::{AttachmentPreviewData, load_local_preview_for_line};
        use std::path::{Component, Path};
        self.file_tree_preview_path = Some(rel_path.to_owned());
        let preview = (|| {
            let p = Path::new(rel_path);
            if p.components().any(|c| matches!(c, Component::ParentDir)) {
                return None;
            }
            if p.is_absolute() {
                let target = p.canonicalize().ok()?;
                if !target.is_file() {
                    return None;
                }
                return Some(load_local_preview_for_line(target, target_end_line));
            }
            if !p
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
            {
                return None;
            }
            let root = self.active_workdir()?.canonicalize().ok()?;
            let target = root.join(rel_path).canonicalize().ok()?;
            if !target.starts_with(&root) || !target.is_file() {
                return None;
            }
            Some(load_local_preview_for_line(target, target_end_line))
        })();
        // Preserve the legacy text accessor; never make a diagnostic or binary
        // blob look like an editable source file.
        self.file_tree_preview_content = match &preview {
            Some(AttachmentPreviewData::Text { content, .. }) => Some(content.clone()),
            _ => None,
        };
        self.right_tabs.1 = preview;
    }

    pub(crate) fn file_preview_data(&self) -> Option<&crate::ui::composer::attachments::AttachmentPreviewData> {
        self.right_tabs.1.as_ref()
    }

    /// Resolves the remembered preferred model ID for creating or switching to `backend`.
    /// For Native, returns `config.default_model_id`. For ACP backends, prefers the backend's
    /// remembered model (validating against live probed choices when available) and falls back to
    /// the backend's advertised `currentValue` or first live choice.
    #[must_use]
    pub fn preferred_model_for_backend(&self, backend: AgentBackend) -> String {
        if backend == AgentBackend::Native {
            return self.config.default_model_id.clone();
        }
        let remembered = self.config.default_model_for_backend(backend);
        let live_opts = self.acp_config_options.get(&backend).and_then(|opts| {
            opts.iter().find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
        });
        let Some(model_opt) = live_opts else {
            return remembered.unwrap_or_default().to_owned();
        };
        if let Some(rem) = remembered
            && (model_opt.choices.iter().any(|c| c.value == rem)
                || (backend != AgentBackend::AcpAntigravity && self.has_gateway_pool_model(rem)))
        {
            return rem.to_owned();
        }
        model_opt
            .current_value
            .as_deref()
            .filter(|cv| model_opt.choices.iter().any(|c| c.value == *cv))
            .map(str::to_owned)
            .or_else(|| model_opt.choices.first().map(|c| c.value.clone()))
            .unwrap_or_default()
    }

    /// Synchronizes the active thread's `model_id` to an ACP backend's live advertised model
    /// (`currentValue` or first live choice) whenever the active backend is `backend` and the
    /// thread currently holds a stale or non-ACP model ID.
    pub fn sync_active_thread_model_for_acp(&mut self, backend: AgentBackend) {
        if backend == AgentBackend::Native || self.active_agent_backend != backend {
            return;
        }
        let Some(opts) = self.acp_config_options.get(&backend) else {
            return;
        };
        let Some(model_opt) = opts.iter().find(|o| {
            o.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                || o.id.eq_ignore_ascii_case("model")
        }) else {
            return;
        };
        if model_opt.choices.is_empty() {
            return;
        }
        let current_model = self
            .active_thread()
            .map(|t| t.model_id.clone())
            .unwrap_or_default();
        if model_opt.choices.iter().any(|c| c.value == current_model)
            || (backend != AgentBackend::AcpAntigravity
                && !current_model.trim().is_empty()
                && self.has_gateway_pool_model(&current_model))
        {
            self.refresh_persisted_thread_context_limits();
            self.reconcile_active_reasoning_effort();
            return;
        }
        let preferred = self
            .config
            .default_model_for_backend(backend)
            .filter(|rem| {
                model_opt.choices.iter().any(|c| c.value == *rem)
                    || (backend != AgentBackend::AcpAntigravity
                        && self.has_gateway_pool_model(rem))
            })
            .map(str::to_owned)
            .or_else(|| {
                model_opt
                    .current_value
                    .as_deref()
                    .filter(|cv| model_opt.choices.iter().any(|c| c.value == *cv))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| model_opt.choices[0].value.clone());
        self.apply_active_model_with_options(&preferred, false, false);
    }

    /// Resolves the model ID recorded onto a newly dispatched turn for `(thread_id, backend)`.
    /// For Native, returns the thread's configured model (or default).
    /// For ACP backends, only returns a model advertised by that backend's live `configOptions`;
    /// never leaks Native's default `claude-sonnet-4-5` onto a Codex/Antigravity/ZCode ACP turn.
    #[must_use]
    pub fn effective_turn_model_id(&self, thread_id: &str, backend: AgentBackend) -> String {
        let thread = self.threads.iter().find(|t| t.id == thread_id);
        let raw = thread.map(|t| t.model_id.as_str()).unwrap_or("").trim();
        if backend == AgentBackend::Native {
            if raw.is_empty() {
                return self.config.default_model_id.clone();
            }
            return raw.to_owned();
        }
        if backend != AgentBackend::AcpAntigravity
            && !raw.is_empty()
            && self.has_gateway_pool_model(raw)
        {
            return raw.to_owned();
        }
        let live_opts = self.acp_config_options.get(&backend).and_then(|opts| {
            opts.iter().find(|o| {
                o.category
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case("model"))
                    || o.id.eq_ignore_ascii_case("model")
            })
        });
        let Some(model_opt) = live_opts else {
            // Preserve a previously verified ACP model persisted on this thread while the
            // background ACP capability probe is still warming up (e.g. right after Desktop
            // restart), while still preventing leaked Native default models.
            if !raw.is_empty()
                && thread.is_some_and(|t| t.agent_backend == backend)
                && raw != self.config.default_model_id
                && !self.has_gateway_pool_model(raw)
            {
                return raw.to_owned();
            }
            return String::new();
        };
        if !raw.is_empty() && model_opt.choices.iter().any(|c| c.value == raw) {
            return raw.to_owned();
        }
        model_opt
            .current_value
            .as_deref()
            .filter(|cv| model_opt.choices.iter().any(|c| c.value == *cv))
            .map(str::to_owned)
            .or_else(|| model_opt.choices.first().map(|c| c.value.clone()))
            .unwrap_or_default()
    }

    /// Returns the currently resolved active UI locale (`QIOQIO_LANG` / OS locale when `System`).
    #[must_use]
    pub fn active_locale(&self) -> Locale {
        self.config.language.resolve()
    }

    /// Switches UI language preference immediately and persists it silently to `desktop.toml`.
    pub fn set_language(&mut self, pref: LanguagePreference) {
        self.config.language = pref;
        self.config.language.resolve().sync_gpui_kit();
        let _ = self.config.save(&self.config_path);
    }

    /// Switches sidebar project grouping mode (`ByProject` / `ChronologicalList`) and persists immediately.
    pub fn set_sidebar_organize_mode(&mut self, mode: crate::domain::SidebarOrganizeMode) {
        if self.config.sidebar_organize_mode == mode {
            return;
        }
        let other = &mut self.inactive_sidebar;
        std::mem::swap(&mut self.sidebar_project_filter, &mut other.project);
        std::mem::swap(&mut self.sidebar_search, &mut other.query);
        std::mem::swap(&mut self.sidebar_search_open, &mut other.search_open);
        std::mem::swap(&mut self.archived_group_open, &mut other.archive_open);
        self.sidebar_selection = Default::default();
        self.config.sidebar_organize_mode = mode;
        let _ = self.config.save(&self.config_path);
    }

    /// Switches sidebar thread sort order (`RecentlyUpdated` / `Created`) and persists immediately.
    pub fn set_sidebar_sort_order(&mut self, order: crate::domain::SidebarSortOrder) {
        self.config.sidebar_sort_order = order;
        let _ = self.config.save(&self.config_path);
    }

    /// Toggles per-project "Show more" / "Show less" thread pagination in the grouped sidebar.
    pub fn toggle_project_list_expanded(&mut self, project_id: &str) {
        if !self.expanded_project_lists.remove(project_id) {
            self.expanded_project_lists.insert(project_id.to_owned());
        }
    }

    /// Opens the ChatGPT/Codex-style centered Quick Search & Command Palette modal.
    pub fn open_quick_search(&mut self) {
        self.command_palette_open = true;
        self.command_palette_query.clear();
        self.command_palette_selected = 0;
    }

    /// Closes the Quick Search & Command Palette modal and clears transient selection state.
    pub fn close_quick_search(&mut self) {
        self.command_palette_open = false;
        self.command_palette_selected = 0;
    }

    /// Persists the interface font size (`14.0..=20.0`, default `16.0`).
    pub fn set_ui_font_size(&mut self, size: f32) {
        let clamped = if size.is_finite() {
            (size.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX) * 2.0).round() / 2.0
        } else {
            crate::infra::config::UI_FONT_SIZE_DEFAULT
        };
        self.config.font_size_ui = clamped;
        let _ = self.config.save(&self.config_path);
    }

    /// Switches the UI font strategy (`Auto` / `System` / `Unified` / `Custom`) while preserving
    /// previously saved custom Latin/CJK family choices.
    pub fn set_ui_font_mode(&mut self, mode: UiFontMode) {
        self.config.ui_typography.mode = mode;
        if mode != UiFontMode::Custom {
            self.ui_font_picker_target = None;
            self.ui_font_picker_query.clear();
            self.ui_font_picker_focus_index = None;
        }
        let _ = self.config.save(&self.config_path);
    }

    /// Sets the custom Latin UI font family independently of `cjk_font_family` and persists silently.
    pub fn set_ui_latin_font(&mut self, family: Option<String>) {
        self.config.ui_typography.latin_font_family = family
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if self.config.ui_typography.latin_font_family.is_some() {
            self.config.ui_typography.mode = UiFontMode::Custom;
        }
        let _ = self.config.save(&self.config_path);
    }

    /// Sets the custom Simplified Chinese UI font family independently of `latin_font_family` and persists silently.
    pub fn set_ui_cjk_font(&mut self, family: Option<String>) {
        self.config.ui_typography.cjk_font_family = family
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if self.config.ui_typography.cjk_font_family.is_some() {
            self.config.ui_typography.mode = UiFontMode::Custom;
        }
        let _ = self.config.save(&self.config_path);
    }

    /// Resets UI typography to default (`Custom` with auto-resolved platform Latin/CJK) and UI font size (`16px`)
    /// without modifying code font or theme.
    pub fn reset_ui_typography_defaults(&mut self) {
        self.config.ui_typography = UiTypographySettings::default();
        self.config.font_size_ui = crate::infra::config::UI_FONT_SIZE_DEFAULT;
        self.ui_font_picker_target = None;
        self.ui_font_picker_query.clear();
        self.ui_font_picker_focus_index = None;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the independent code syntax highlighting theme (`Auto` or explicit `tm-themes` entry).
    pub fn set_code_theme(&mut self, pref: CodeThemePreference) {
        self.config.code_theme = pref;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the preferred monospace font family (`None` = auto-detect installed font).
    pub fn set_code_font_family(&mut self, family: Option<String>) {
        self.config.code_font_family = family
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let _ = self.config.save(&self.config_path);
    }

    /// Persists the independent code font size (`11.0..=18.0`, default `13.5px`).
    pub fn set_code_font_size(&mut self, size: f32) {
        let clamped = if size.is_finite() {
            (size.clamp(CODE_FONT_SIZE_MIN, CODE_FONT_SIZE_MAX) * 2.0).round() / 2.0
        } else {
            crate::infra::config::CODE_FONT_SIZE_DEFAULT
        };
        self.config.font_size_code = clamped;
        let _ = self.config.save(&self.config_path);
    }

    /// Returns whether `model_id` is pinned in the user's favorite models list.
    #[must_use]
    pub fn is_favorite_model(&self, model_id: &str) -> bool {
        self.config
            .favorite_model_ids
            .iter()
            .any(|id| id == model_id)
    }

    /// Toggles `model_id` inside `config.favorite_model_ids` and persists silently.
    pub fn toggle_favorite_model(&mut self, model_id: &str) -> bool {
        let now_fav = if let Some(pos) = self
            .config
            .favorite_model_ids
            .iter()
            .position(|id| id == model_id)
        {
            self.config.favorite_model_ids.remove(pos);
            false
        } else {
            self.config.favorite_model_ids.push(model_id.to_owned());
            true
        };
        let _ = self.config.save(&self.config_path);
        now_fav
    }

    /// Returns real supported reasoning effort levels for the active thread's `(AgentBackend, model_id)`.
    #[must_use]
    pub fn active_supported_reasoning_efforts(&self) -> Option<ReasoningEffortSupport> {
        let backend = self.active_agent_backend;
        let fallback_model;
        let model_id = match self.active_thread() {
            Some(t) => t.model_id.as_str(),
            None => {
                fallback_model = self.preferred_model_for_backend(backend);
                fallback_model.as_str()
            }
        };
        let opts = self
            .acp_config_options
            .get(&backend)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        supported_reasoning_efforts(backend, model_id, opts)
    }

    /// Re-validates the active thread's `reasoning_effort` against the currently selected
    /// `(AgentBackend, model_id)` so unsupported efforts are never sent or shown as active.
    pub fn reconcile_active_reasoning_effort(&mut self) {
        let Some(support) = self.active_supported_reasoning_efforts() else {
            return;
        };
        self.update_active_thread(|t| {
            if !support.levels.contains(&t.reasoning_effort) {
                t.reasoning_effort = support.default;
            }
        });
    }

    /// Persists the window close behavior (`Quit` vs `HideToBackground`).
    pub fn set_close_behavior(&mut self, behavior: WindowCloseBehavior) {
        self.config.close_behavior = behavior;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists whether M6 complexity-aware adaptive plugin routing (`QIOQIO_ADAPTIVE_PLUGINS=1`)
    /// is enabled for live Harness turns.
    pub fn set_adaptive_plugin_routing(&mut self, enabled: bool) {
        self.config.adaptive_plugin_routing = enabled;
        let _ = self.config.save(&self.config_path);
    }

    /// Distills the active thread into a reusable local `SKILL.md` under
    /// `<active_workdir>/.qioqio/skills/<slug>/SKILL.md` (or `$QIOQIO_HOME/skills/<slug>/SKILL.md`),
    /// then refreshes `local_skills` so `$<slug>` is immediately available in Composer.
    pub fn distill_active_thread_to_skill(&mut self, raw_name: &str) -> Result<PathBuf, String> {
        let slug: String = raw_name
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .to_owned();
        if slug.is_empty() {
            return Err("Usage: /distill <skill-name> (alphanumeric/hyphens)".to_owned());
        }
        let timeline = self.active_timeline().to_vec();
        if timeline.is_empty() {
            return Err("Active thread is empty; run a conversation before distilling.".to_owned());
        }
        let thread_title = self
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| slug.clone());
        let desc = format!("Distilled from QioQio thread: {}", thread_title.replace('"', "'"));

        let mut body = format!(
            "---\nname: {slug}\ndescription: \"{desc}\"\n---\n\n# {slug}\n\nDistilled workflow captured from QioQio Desktop thread `{thread_title}`.\n\n## Steps & Verified Findings\n\n"
        );
        for item in &timeline {
            match item {
                TimelineItem::UserMessage { text, .. } if !text.trim().is_empty() => {
                    body.push_str("### Task\n");
                    body.push_str(text.trim());
                    body.push_str("\n\n");
                }
                TimelineItem::AssistantTurn { markdown, .. } if !markdown.trim().is_empty() => {
                    body.push_str("### Outcome\n");
                    body.push_str(markdown.trim());
                    body.push_str("\n\n");
                }
                _ => {}
            }
        }

        let base_dir = self
            .active_workdir()
            .map(|wd| wd.join(".qioqio").join("skills"))
            .unwrap_or_else(|| {
                let home = std::env::var("QIOQIO_HOME")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        DesktopConfig::desktop_home_dir()
                            .parent()
                            .map(PathBuf::from)
                            .unwrap_or_else(DesktopConfig::desktop_home_dir)
                    });
                home.join("skills")
            });
        let skill_dir = base_dir.join(&slug);
        std::fs::create_dir_all(&skill_dir)
            .map_err(|e| format!("failed creating {}: {e}", skill_dir.display()))?;
        let skill_path = skill_dir.join("SKILL.md");
        std::fs::write(&skill_path, body)
            .map_err(|e| format!("failed writing {}: {e}", skill_path.display()))?;
        self.refresh_local_skills();
        self.push_toast(
            ToastLevel::Success,
            format!("Distilled ${slug}"),
            Some(skill_path.display().to_string()),
        );
        Ok(skill_path)
    }

    /// Persists whether local `qioqiod` should be auto-started on desktop launch.
    pub fn set_auto_start_daemon(&mut self, enabled: bool) {
        self.config.auto_start_daemon = enabled;
        let _ = self.config.save(&self.config_path);
    }

    /// Persists whether interrupted tasks should automatically resume after Desktop restarts.
    pub fn set_auto_resume_interrupted_tasks(&mut self, enabled: bool) {
        self.config.auto_resume_interrupted_tasks = enabled;
        let _ = self.config.save(&self.config_path);
    }
}
