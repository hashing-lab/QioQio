use super::*;

impl AppState {
    /// Clones a remote Git URL (or `owner/repo`) into `~/qioqio-workspaces/<repo>` and adds it as a Project.
    pub fn clone_git_repo_live(&self, raw_url: String, cx: &mut Context<Self>) {
        let dest_parent = std::env::var("QIOQIO_WORKSPACES_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| std::env::temp_dir())
                    .join("qioqio-workspaces")
            });
        let rt = self.store.runtime.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_clone_repo(&raw_url, &dest_parent);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(cloned_dir) => {
                            this.store.add_project_from_path(&cloned_dir);
                            this.refresh_live_git_diff(cx);
                            this.store.push_toast(
                                ToastLevel::Success,
                                "Repository Cloned",
                                Some(cloned_dir.display().to_string()),
                            );
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                "Git Clone Failed",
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

    /// Switches the active real Git repository to `branch` and refreshes diffs/branches.
    /// If `branch` is already checked out in another linked worktree (or the main checkout),
    /// attaches smoothly to that worktree instead of failing with a Git worktree conflict.
    pub fn checkout_branch_live(&mut self, branch: String, cx: &mut Context<Self>) {
        if self.store.is_active_thread_workspace_locked() {
            self.store.close_workspace_shelf_popovers();
            cx.notify();
            return;
        }
        let Some(dir) = self
            .store
            .active_workdir()
            .filter(|d| detect_git_branch(d).is_some())
        else {
            return;
        };
        if let Some(occupied) = self
            .store
            .git_worktrees
            .iter()
            .find(|wt| {
                wt.branch.as_deref() == Some(branch.as_str())
                    && !paths_refer_to_same_dir(&wt.path, &dir)
            })
            .cloned()
        {
            self.attach_existing_worktree_live(occupied, cx);
            return;
        }
        let active_tid = self.store.active_thread_id.clone();
        self.store.worktree_op_in_flight = true;
        cx.notify();
        let rt = self.store.runtime.clone();
        let branch_clone = branch.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_checkout_branch(&dir, &branch_clone);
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
                            if let Some(tid) = active_tid
                                && let Some(t) = this.store.threads.iter_mut().find(|t| t.id == tid)
                                && let WorkspaceStrategy::Worktree {
                                    branch: ref mut wt_branch,
                                    ..
                                } = t.workspace_strategy
                            {
                                *wt_branch = branch.clone();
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
                                    Locale::EnUs => format!("Failed switching to {branch}"),
                                    Locale::ZhCn => format!("切换至分支 {branch} 失败"),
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

    /// Toggles staging for a diff file: executes real `git add` / `git reset` on local repos
    /// and refreshes the live Git snapshot; falls back to in-memory toggle for demo presets.
    pub fn toggle_diff_file_staged_live(&mut self, file_id: String, cx: &mut Context<Self>) {
        let maybe_real = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .filter(|d| detect_git_branch(d).is_some());
        let maybe_file = self
            .store
            .active_diffs()
            .iter()
            .find(|f| f.id == file_id)
            .map(|f| (f.path.clone(), !f.staged));

        let (Some(dir), Some((rel_path, next_staged))) = (maybe_real, maybe_file) else {
            self.store.toggle_diff_file_staged(&file_id);
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let path_for_toast = rel_path.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_stage_file(&dir, &rel_path, next_staged);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    match result {
                        Ok(()) => {
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                format!(
                                    "Failed {} {path_for_toast}",
                                    if next_staged { "staging" } else { "unstaging" }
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

    /// Executes a real `git commit -m <message>` on a local Git repo (auto-staging all changes
    /// if nothing is currently staged), or preserves mock toast behavior on virtual demo presets.
    /// Rejects empty commit messages instead of silently synthesizing a placeholder commit.
    pub fn commit_active_project_live(&mut self, raw_message: String, cx: &mut Context<Self>) {
        let locale = self.store.active_locale();
        let title = raw_message.trim().to_string();
        if title.is_empty() {
            self.store.push_toast(
                ToastLevel::Warning,
                tr(locale, "Commit message required", "请填写提交信息"),
                Some(
                    tr(
                        locale,
                        "Enter a commit message before committing.",
                        "请先输入提交信息再执行提交。",
                    )
                    .to_owned(),
                ),
            );
            cx.notify();
            return;
        }
        let maybe_real = self
            .store
            .active_project()
            .and_then(|p| resolve_existing_dir(&p.root_path))
            .filter(|d| detect_git_branch(d).is_some());

        let Some(dir) = maybe_real else {
            self.store.git_modal_open = false;
            self.store.push_toast(
                ToastLevel::Success,
                tr(locale, "Committed (demo preset)", "已提交（演示预设）"),
                Some(title),
            );
            cx.notify();
            return;
        };

        let rt = self.store.runtime.clone();
        let msg_clone = title.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        rt.spawn_blocking(move || {
            let res = git_commit_staged(&dir, &msg_clone, true);
            let _ = tx.send(res);
        });
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            if let Ok(result) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    let loc = this.store.active_locale();
                    match result {
                        Ok(sha) => {
                            this.store.git_modal_open = false;
                            this.store.push_toast(
                                ToastLevel::Success,
                                match loc {
                                    Locale::EnUs => format!("Committed {sha}"),
                                    Locale::ZhCn => format!("已提交 {sha}"),
                                },
                                Some(title),
                            );
                            this.refresh_live_git_diff(cx);
                        }
                        Err(err) => {
                            this.store.push_toast(
                                ToastLevel::Error,
                                tr(loc, "Git commit failed", "Git 提交失败"),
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
