//! Task-scoped Git worktree diff selection, merge, and discard helpers.

use super::super::*;

impl DesktopStore {
    /// Selects a task-scoped worktree in the Diff dock so the user can inspect its changes.
    pub fn select_task_worktree_diff(
        &mut self,
        thread_id: &str,
        task_id: &str,
    ) -> Option<RoomTaskWorktree> {
        let wt = self
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref())
            .and_then(|cfg| cfg.task_worktrees.iter().find(|w| w.task_id == task_id))
            .cloned()?;
        self.diff_scope = DiffScope::TaskWorktree {
            task_id: wt.task_id.clone(),
            branch: wt.branch.clone(),
            path: wt.path.clone(),
        };
        self.selected_room_inspector = None;
        self.child_review_expanded = false;
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::Diff;
        Some(wt)
    }

    /// Removes `task_id` from `RoomConfig.task_worktrees`, persists the thread, and resets
    /// `diff_scope` if it was viewing the removed task worktree.
    pub fn remove_task_worktree_record(
        &mut self,
        thread_id: &str,
        task_id: &str,
    ) -> Option<RoomTaskWorktree> {
        let t = self.threads.iter_mut().find(|t| t.id == thread_id)?;
        let cfg = t.room_config.as_mut()?;
        let pos = cfg.task_worktrees.iter().position(|w| w.task_id == task_id)?;
        let removed = cfg.task_worktrees.remove(pos);
        let _ = self.db.upsert_thread(t);
        if matches!(
            &self.diff_scope,
            DiffScope::TaskWorktree { task_id: cur, .. } if cur == task_id
        ) {
            self.diff_scope = DiffScope::Uncommitted;
        }
        Some(removed)
    }

}

impl AppState {
    /// Selects a task-scoped worktree in the Diff dock and refreshes its live Git diff snapshot.
    pub fn select_task_worktree_diff(
        &mut self,
        thread_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(wt) = self.store.select_task_worktree_diff(&thread_id, &task_id) else {
            return;
        };
        cx.notify();
        self.inspect_task_worktree_diff_live(thread_id, wt.path, cx);
    }

    /// Merges a task-scoped worktree branch into the project's base checkout, removes the linked
    /// worktree directory, and clears the entry from `RoomConfig.task_worktrees`.
    pub fn merge_task_worktree(
        &mut self,
        thread_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(wt) = self
            .store
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref())
            .and_then(|cfg| cfg.task_worktrees.iter().find(|w| w.task_id == task_id))
            .cloned()
        else {
            return;
        };
        self.merge_and_cleanup_task_worktree_live(thread_id, wt, cx);
    }

    /// Discards a task-scoped worktree from disk without merging and removes its record.
    pub fn discard_task_worktree(
        &mut self,
        thread_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(wt) = self
            .store
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.room_config.as_ref())
            .and_then(|cfg| cfg.task_worktrees.iter().find(|w| w.task_id == task_id))
            .cloned()
        else {
            return;
        };
        self.discard_task_worktree_live(thread_id, wt, cx);
    }
}
