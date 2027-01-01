use super::*;

impl AppState {
    /// Toggles the active thread between `Current checkout` and a real isolated Git Worktree.
    pub fn toggle_workspace_strategy_live(&mut self, cx: &mut Context<Self>) {
        let is_currently_worktree = self
            .store
            .active_thread()
            .is_some_and(|t| t.workspace_strategy.is_worktree());
        if is_currently_worktree {
            self.switch_to_main_checkout_live(cx);
            return;
        }
        let has_real_git = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .is_some_and(|d| detect_git_branch(&d).is_some());
        if !has_real_git {
            self.store.toggle_workspace_strategy();
            cx.notify();
            return;
        }
        self.create_new_worktree_live(None, cx);
    }

    /// Creates a brand-new isolated Git worktree under the canonical root
    /// (`$QIOQIO_WORKTREES_DIR` / `~/.qioqio/worktrees/<repo>/<branch>`) and attaches the active
    /// thread without modifying the main repository checkout.
    pub fn create_new_worktree_live(
        &mut self,
        custom_branch: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        let Some(tid) = self.store.active_thread_id.clone() else {
            return;
        };
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .and_then(|d| {
                detect_git_branch(&d)?;
                Some(git_main_worktree_root(&d).unwrap_or(d))
            })
        else {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(locale, "No local Git repository", "当前项目不是本地 Git 仓库"),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Open a local Git repository before creating an isolated worktree.",
                        "请先打开本地 Git 仓库后再创建隔离 Worktree。",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return;
        };

        let branch = match custom_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match validate_git_branch_name(raw) {
                Ok(valid) => valid,
                Err(err) => {
                    self.store.push_toast(ToastLevel::Warning, "Invalid branch name", Some(err));
                    cx.notify();
                    return;
                }
            },
            None => {
                let prefix = self.store.config.worktree_prefix.clone();
                let mut candidate = format!("{prefix}wt-{}", &Uuid::new_v4().simple().to_string()[..6]);
                while self.store.git_branches.iter().any(|b| b == &candidate)
                    || self
                        .store
                        .git_worktrees
                        .iter()
                        .any(|wt| wt.branch.as_deref() == Some(candidate.as_str()))
                {
                    candidate = format!("{prefix}wt-{}", &Uuid::new_v4().simple().to_string()[..6]);
                }
                candidate
            }
        };

        let wt_root = self.store.config.resolve_worktree_root_dir();
        let mut wt_path = compute_canonical_worktree_path(&wt_root, &repo_dir, &branch);
        if wt_path.exists() && !wt_path.join(".git").exists() {
            let suffix = &Uuid::new_v4().simple().to_string()[..4];
            let next_name = format!(
                "{}-{suffix}",
                wt_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("worktree")
            );
            wt_path.set_file_name(next_name);
        }

        self.store.worktree_op_in_flight = true;
        cx.notify();

        let rt = self.store.runtime.clone();
        let branch_clone = branch.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_add(&repo_dir, &branch_clone, &wt_path);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    let locale = this.store.active_locale();
                    match result {
                        Ok(created_path) => {
                            let path_str = created_path.display().to_string();
                            let short_path = shorten_display_path(&created_path);
                            if let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid) {
                                t.workspace_strategy = WorkspaceStrategy::Worktree {
                                    branch: branch.clone(),
                                    path: path_str,
                                };
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.branch_switcher_open = false;
                            this.store.env_switcher_open = false;
                            this.store.env_ssh_submenu_open = false;
                            this.store.branch_create_mode = false;
                            this.store.branch_switcher_query.clear();
                            this.store.sync_terminal_cwd_to_active_project();
                            this.refresh_live_git_diff(cx);
                            let _ = short_path;
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                crate::i18n::tr(locale, "Git Worktree Failed", "创建 Worktree 失败"),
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

    /// Attaches the active thread to an existing Git worktree discovered via `git worktree list`.
    pub fn attach_existing_worktree_live(&mut self, wt: GitWorktreeInfo, cx: &mut Context<Self>) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        if wt.is_main {
            self.switch_to_main_checkout_live(cx);
            return;
        }
        let locale = self.store.active_locale();
        if !wt.path.is_dir() {
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(locale, "Worktree folder missing", "Worktree 目录不存在"),
                Some(shorten_display_path(&wt.path)),
            );
            self.refresh_live_git_diff(cx);
            cx.notify();
            return;
        }
        let branch_label = wt
            .branch
            .clone()
            .or_else(|| detect_git_branch(&wt.path))
            .unwrap_or_else(|| {
                let short_sha: String = wt.head_sha.chars().take(7).collect();
                if short_sha.is_empty() {
                    "detached".to_string()
                } else {
                    short_sha
                }
            });
        let path_str = wt.path.display().to_string();
        let short_path = shorten_display_path(&wt.path);
        if let Some(tid) = self.store.active_thread_id.clone()
            && let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid)
        {
            t.workspace_strategy = WorkspaceStrategy::Worktree {
                branch: branch_label.clone(),
                path: path_str,
            };
            let _ = self.store.db.upsert_thread(t);
        }
        self.store.branch_switcher_open = false;
        self.store.env_switcher_open = false;
        self.store.env_ssh_submenu_open = false;
        self.store.branch_create_mode = false;
        self.store.branch_switcher_query.clear();
        let _ = short_path;
        self.store.sync_terminal_cwd_to_active_project();
        self.refresh_live_git_diff(cx);
        cx.notify();
    }

    /// Switches the active thread back to the main repository checkout (`WorkspaceStrategy::Local`)
    /// without deleting any linked worktrees on disk.
    pub fn switch_to_main_checkout_live(&mut self, cx: &mut Context<Self>) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        let locale = self.store.active_locale();
        if let Some(tid) = self.store.active_thread_id.clone()
            && let Some(t) = self.store.threads.iter_mut().find(|t| t.id == tid)
        {
            t.workspace_strategy = WorkspaceStrategy::Local;
            let _ = self.store.db.upsert_thread(t);
        }
        self.store.branch_switcher_open = false;
        self.store.env_switcher_open = false;
        self.store.env_ssh_submenu_open = false;
        self.store.branch_create_mode = false;
        self.store.branch_switcher_query.clear();
        let _ = locale;
        self.store.sync_terminal_cwd_to_active_project();
        self.refresh_live_git_diff(cx);
        cx.notify();
    }

    /// Creates a new local Git branch from current HEAD and checks it out (`git checkout -b`).
    pub fn create_and_checkout_branch_live(
        &mut self,
        raw_branch: String,
        cx: &mut Context<Self>,
    ) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        let locale = self.store.active_locale();
        let clean = match validate_git_branch_name(&raw_branch) {
            Ok(b) => b,
            Err(err) => {
                self.store.push_toast(
                    ToastLevel::Warning,
                    crate::i18n::tr(locale, "Invalid branch name", "分支名不合法"),
                    Some(err),
                );
                cx.notify();
                return;
            }
        };
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(locale, "No local Git repository", "当前项目不是本地 Git 仓库"),
                None,
            );
            cx.notify();
            return;
        };
        let active_tid = self.store.active_thread_id.clone();
        self.store.worktree_op_in_flight = true;
        cx.notify();

        let rt = self.store.runtime.clone();
        let branch_clone = clean.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_create_and_checkout_branch(&dir, &branch_clone);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    let locale = this.store.active_locale();
                    match result {
                        Ok(created) => {
                            if let Some(tid) = active_tid
                                && let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid)
                                && let WorkspaceStrategy::Worktree { ref mut branch, .. } =
                                    t.workspace_strategy
                            {
                                *branch = created.clone();
                                let _ = this.store.db.upsert_thread(t);
                            }
                            this.store.branch_switcher_open = false;
                            this.store.branch_create_mode = false;
                            this.store.branch_switcher_query.clear();
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                match locale {
                                    Locale::EnUs => format!("Failed creating branch {clean}"),
                                    Locale::ZhCn => format!("创建分支 {clean} 失败"),
                                },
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

    /// Removes any linked Git worktree by disk path and resets any threads bound to it back to `Local`.
    pub fn remove_worktree_by_path_live(
        &mut self,
        wt_path: PathBuf,
        branch: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .map(|d| git_main_worktree_root(&d).unwrap_or(d))
        else {
            return;
        };
        self.store.worktree_op_in_flight = true;
        cx.notify();

        let rt = self.store.runtime.clone();
        let wt_path_clone = wt_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_remove(&repo_dir, &wt_path_clone);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    let locale = this.store.active_locale();
                    match result {
                        Ok(()) => {
                            let target_str = wt_path.display().to_string();
                            for t in &mut this.store.threads {
                                let mut dirty = false;
                                let matches = match &t.workspace_strategy {
                                    WorkspaceStrategy::Worktree { path, .. } => {
                                        path == &target_str
                                            || paths_refer_to_same_dir(
                                                std::path::Path::new(path),
                                                &wt_path,
                                            )
                                    }
                                    WorkspaceStrategy::Local => false,
                                };
                                if matches {
                                    t.workspace_strategy = WorkspaceStrategy::Local;
                                    dirty = true;
                                }
                                if let Some(cfg) = t.room_config.as_mut() {
                                    let before = cfg.task_worktrees.len();
                                    cfg.task_worktrees.retain(|w| {
                                        w.path != target_str
                                            && !paths_refer_to_same_dir(
                                                std::path::Path::new(&w.path),
                                                &wt_path,
                                            )
                                    });
                                    if cfg.task_worktrees.len() != before {
                                        dirty = true;
                                    }
                                }
                                if dirty {
                                    let _ = this.store.db.upsert_thread(t);
                                }
                            }
                            if let DiffScope::TaskWorktree { ref path, .. } = this.store.diff_scope
                                && (path == &target_str
                                    || paths_refer_to_same_dir(
                                        std::path::Path::new(path),
                                        &wt_path,
                                    ))
                            {
                                this.store.diff_scope = DiffScope::Uncommitted;
                            }
                            this.store.sync_terminal_cwd_to_active_project();
                            this.refresh_live_git_diff(cx);
                            let _ = branch;
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                crate::i18n::tr(
                                    locale,
                                    "Remove Worktree Failed",
                                    "移除 Worktree 失败",
                                ),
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

    /// Merges the active thread's Git Worktree branch cleanly into the project's base checkout.
    pub fn merge_active_worktree_live(&mut self, cx: &mut Context<Self>) {
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
        else {
            return;
        };
        let Some(WorkspaceStrategy::Worktree { branch, .. }) =
            self.store.active_thread().map(|t| t.workspace_strategy.clone())
        else {
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_merge_into_base(&repo_dir, &branch);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(msg) => {
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(ToastLevel::Success, "Worktree Merged", Some(msg));
                        }
                        Err(err) => {
                            this.store.push_toast(ToastLevel::Error, "Worktree Merge Failed", Some(err));
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Removes the active thread's isolated Git Worktree from disk and switches the thread back to Local.
    pub fn remove_active_worktree_live(&mut self, cx: &mut Context<Self>) {
        let Some(repo_dir) = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
        else {
            return;
        };
        let Some(WorkspaceStrategy::Worktree { path, branch }) =
            self.store.active_thread().map(|t| t.workspace_strategy.clone())
        else {
            return;
        };
        let wt_path = resolve_existing_dir(&path).unwrap_or_else(|| repo_dir.join(&path));
        self.remove_worktree_by_path_live(wt_path, Some(branch), cx);
    }

    /// Pushes the active project's current branch and creates a PR via non-blocking `gh`
    /// (falling back to copying/reporting the GitHub/GitLab compare PR URL when `gh` is unavailable).
    pub fn push_and_create_pr_live(&mut self, title: String, cx: &mut Context<Self>) {
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            self.store.push_toast(
                ToastLevel::Warning,
                "No local Git repository",
                Some("Open a local Git project before pushing or creating a PR.".into()),
            );
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_push_and_smart_pr(&dir, &title);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(outcome) => {
                            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                outcome.url.clone(),
                            ));
                            let heading = if outcome.created_via_gh {
                                format!("Pull Request Created ({})", outcome.branch)
                            } else {
                                format!("Branch Pushed · PR URL Copied ({})", outcome.branch)
                            };
                            this.store.push_toast(
                                ToastLevel::Success,
                                heading,
                                Some(outcome.url),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Push / PR Failed",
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

    /// Inspects a task-scoped Room worktree directory on a background thread and applies its
    /// diff snapshot to `thread_id`.
    pub(in crate::state::app_state) fn inspect_task_worktree_diff_live(
        &self,
        thread_id: String,
        wt_path: String,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = resolve_existing_dir(&wt_path) else {
            return;
        };
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let snap = inspect_workspace_git(&dir);
            let _ = tx.send(snap);
        });
        let wt_path_expected = wt_path.clone();
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(snap) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let still_viewing = this.store.active_thread_id.as_deref()
                        == Some(thread_id.as_str())
                        && matches!(
                            &this.store.diff_scope,
                            DiffScope::TaskWorktree { path, .. } if path == &wt_path_expected
                        );
                    if still_viewing {
                        this.store.apply_git_snapshot_with_scope(&thread_id, snap, true);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn is_task_worktree_in_use_by_active_turn(&self, thread_id: &str, task_id: &str) -> bool {
        self.store
            .timelines
            .get(thread_id)
            .is_some_and(|items| {
                items.iter().any(|item| {
                    matches!(
                        item,
                        TimelineItem::AssistantTurn {
                            is_streaming: true,
                            task_worktree_id: Some(wt_id),
                            ..
                        } if wt_id == task_id
                    )
                })
            })
    }

    /// Merges a task-scoped Room worktree branch into the thread's base checkout (honoring
    /// thread-level worktrees), removes the linked worktree and temporary branch, and clears its
    /// record from `RoomConfig.task_worktrees`.
    pub(in crate::state::app_state) fn merge_and_cleanup_task_worktree_live(
        &mut self,
        thread_id: String,
        wt: RoomTaskWorktree,
        cx: &mut Context<Self>,
    ) {
        if self.is_task_worktree_in_use_by_active_turn(&thread_id, &wt.task_id) {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(
                    locale,
                    "Task worktree is in use",
                    "任务工作树正在使用中",
                ),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Wait for or cancel the active member turn before merging this worktree.",
                        "请等待或取消正在使用该工作树的成员后再合并。",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return;
        }
        let merge_target_dir = self
            .store
            .workdir_for_thread(&thread_id)
            .or_else(|| {
                self.store
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .and_then(|t| self.store.projects.iter().find(|p| p.id == t.project_id))
                    .or_else(|| self.store.active_project())
                    .and_then(|p| resolve_existing_dir(&p.root_path))
            });
        let Some(merge_target_dir) = merge_target_dir else {
            return;
        };
        let repo_dir = git_main_worktree_root(&merge_target_dir)
            .unwrap_or_else(|| merge_target_dir.clone());
        self.store.worktree_op_in_flight = true;
        cx.notify();

        let branch = wt.branch.clone();
        let task_id = wt.task_id.clone();
        let wt_path = resolve_existing_dir(&wt.path).unwrap_or_else(|| repo_dir.join(&wt.path));
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_worktree_merge_into_base(&merge_target_dir, &branch).map(|merge_msg| {
                let remove_err = if wt_path.exists() {
                    git_worktree_remove(&repo_dir, &wt_path).err()
                } else {
                    None
                };
                if remove_err.is_none() {
                    let _ = git_delete_branch(&repo_dir, &branch);
                }
                (merge_msg, remove_err)
            });
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    match result {
                        Ok((merge_msg, remove_err)) => {
                            this.store.remove_task_worktree_record(&thread_id, &task_id);
                            this.refresh_live_git_diff(cx);
                            let detail = match remove_err {
                                Some(err) => format!("{merge_msg} (cleanup warning: {err})"),
                                None => merge_msg,
                            };
                            this.store.push_toast(
                                ToastLevel::Success,
                                "Task Worktree Merged",
                                Some(detail),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Task Worktree Merge Failed",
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

    /// Removes a task-scoped Room worktree and its temporary branch from disk without merging and
    /// removes its record.
    pub(in crate::state::app_state) fn discard_task_worktree_live(
        &mut self,
        thread_id: String,
        wt: RoomTaskWorktree,
        cx: &mut Context<Self>,
    ) {
        if self.is_task_worktree_in_use_by_active_turn(&thread_id, &wt.task_id) {
            let locale = self.store.active_locale();
            self.store.push_toast(
                ToastLevel::Warning,
                crate::i18n::tr(
                    locale,
                    "Task worktree is in use",
                    "任务工作树正在使用中",
                ),
                Some(
                    crate::i18n::tr(
                        locale,
                        "Wait for or cancel the active member turn before discarding this worktree.",
                        "请等待或取消正在使用该工作树的成员后再丢弃。",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return;
        }
        let repo_dir = self
            .store
            .workdir_for_thread(&thread_id)
            .or_else(|| {
                self.store
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .and_then(|t| self.store.projects.iter().find(|p| p.id == t.project_id))
                    .or_else(|| self.store.active_project())
                    .and_then(|p| resolve_existing_dir(&p.root_path))
            })
            .map(|d| git_main_worktree_root(&d).unwrap_or(d));
        let Some(repo_dir) = repo_dir else {
            self.store.remove_task_worktree_record(&thread_id, &wt.task_id);
            cx.notify();
            return;
        };
        self.store.worktree_op_in_flight = true;
        cx.notify();

        let task_id = wt.task_id.clone();
        let branch = wt.branch.clone();
        let wt_path = resolve_existing_dir(&wt.path).unwrap_or_else(|| repo_dir.join(&wt.path));
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = if wt_path.exists() {
                git_worktree_remove(&repo_dir, &wt_path)
            } else {
                Ok(())
            };
            if res.is_ok() {
                let _ = git_delete_branch(&repo_dir, &branch);
            }
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    this.store.worktree_op_in_flight = false;
                    match result {
                        Ok(()) => {
                            this.store.remove_task_worktree_record(&thread_id, &task_id);
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Remove Task Worktree Failed",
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
