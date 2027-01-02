use std::path::{Component, Path};

use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ScheduleReviewLink {
    pub(crate) schedule_id: String,
    pub(crate) thread_id: String,
    pub(crate) turn_id: String,
    pub(crate) checkpoint: Option<(String, usize)>,
    pub(crate) workspace_root: Option<String>,
    pub(crate) artifacts: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ReviewLineAnchor {
    pub(crate) thread_id: String,
    pub(crate) scope: DiffScope,
    pub(crate) file: String,
    pub(crate) hunk: String,
    pub(crate) path: String,
    pub(crate) line: DiffLine,
}

impl ReviewLineAnchor {
    pub(crate) fn is_current(&self, store: &DesktopStore) -> bool {
        store.active_thread_id.as_deref() == Some(self.thread_id.as_str())
            && store.diff_scope == self.scope
            && store.active_project().is_some_and(|project| !project.is_remote())
            && store.active_diffs().iter().any(|file| {
                file.id == self.file && file.path == self.path
                    && file.hunks.iter().any(|hunk| hunk.id == self.hunk && hunk.lines.contains(&self.line))
            })
    }
}

impl DesktopStore {
    pub(crate) fn save_observed_schedule_review(
        &mut self, schedule_id: &str, run_id: &str, thread_id: &str, turn_id: &str,
    ) {
        let Some(timeline) = self.timelines.get(thread_id) else { return };
        let Some(position) = timeline.iter().position(|item| {
            matches!(item, TimelineItem::AssistantTurn { id, .. } if id == turn_id)
        }) else { return };
        let TimelineItem::AssistantTurn { work_log, .. } = &timeline[position] else { return };
        let checkpoint = timeline[..position].iter().rev()
            .find(|item| !matches!(item, TimelineItem::UserMessage { .. }))
            .and_then(|item| {
                let TimelineItem::CheckpointMarker { id, turn_index, .. } = item else { return None };
                Some((id.clone(), *turn_index))
            });
        let root = self
            .workdir_for_thread(thread_id)
            .and_then(|path| path.canonicalize().ok());
        let mut artifacts = Vec::new();
        if let Some(root) = &root {
            for entry in work_log.iter().filter(|entry| entry.kind == ToolKind::Write && entry.status == ToolStatus::Success) {
                if let Some(path) = bounded_artifact(root, &entry.target)
                    && !artifacts.contains(&path) && artifacts.len() < 12
                {
                    artifacts.push(path);
                }
            }
        }
        let link = ScheduleReviewLink {
            schedule_id: schedule_id.to_owned(), thread_id: thread_id.to_owned(), turn_id: turn_id.to_owned(),
            checkpoint, workspace_root: root.map(|path| path.to_string_lossy().into_owned()), artifacts,
        };
        if self.db.save_schedule_review_link(run_id, &link).is_ok() {
            self.schedule_review_links = self.db.load_schedule_review_links()
                .unwrap_or_else(|_| std::mem::take(&mut self.schedule_review_links));
        }
    }

    pub(crate) fn schedule_review(&self, schedule_id: &str, run_id: &str) -> Option<&ScheduleReviewLink> {
        let link = self.schedule_review_links.get(run_id)?;
        (link.schedule_id == schedule_id
            && self.threads.iter().any(|thread| thread.id == link.thread_id && !thread.archived)
            && self.timelines.get(&link.thread_id).is_some_and(|timeline| timeline.iter().any(|item| {
                matches!(item, TimelineItem::AssistantTurn { id, .. } if id == &link.turn_id)
            })))
            .then_some(link)
    }

    pub(crate) fn open_schedule_review(&mut self, schedule_id: &str, run_id: &str, artifact: Option<&str>) {
        let Some(link) = self.schedule_review(schedule_id, run_id).cloned() else { return };
        self.select_thread(&link.thread_id);
        self.focused_timeline_item_id = Some(link.turn_id.clone());
        if let Some(path) = artifact {
            if link.artifacts.iter().any(|entry| entry == path)
                && let Some(root) = self.active_workdir().and_then(|root| root.canonicalize().ok())
                && link.workspace_root.as_deref() == root.to_str()
                && bounded_artifact(&root, path).as_deref() == Some(path)
            {
                self.right_dock_open = true;
                self.right_dock_tab = RightDockTab::Files;
                self.open_file_tree_preview(path);
            }
        } else if let Some((marker, turn)) = link.checkpoint
            && self.active_timeline().iter().any(|item| matches!(item,
                TimelineItem::CheckpointMarker { id, turn_index, .. } if *id == marker && *turn_index == turn))
        {
            if let Some(file) = self
                .active_diffs()
                .iter()
                .find(|file| file.checkpoint_turn == Some(turn))
            {
                self.selected_diff_file_id = Some(file.id.clone());
                self.diff_scope = DiffScope::Checkpoint(turn);
            } else {
                self.selected_diff_file_id = self.active_diffs().first().map(|f| f.id.clone());
                self.diff_scope = DiffScope::Uncommitted;
            }
            self.right_dock_open = true;
            self.right_dock_tab = RightDockTab::Diff;
        }
    }
}

fn bounded_artifact(root: &Path, raw: &str) -> Option<String> {
    let input = Path::new(raw.trim());
    let rel = if input.is_absolute() { input.strip_prefix(root).ok()? } else { input };
    if !rel.components().all(|part| matches!(part, Component::Normal(part) if !part.to_string_lossy().starts_with('.'))) {
        return None;
    }
    let ext = rel.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "md" | "txt" | "rst" | "adoc" | "csv" | "tsv") {
        return None;
    }
    let canonical = root.join(rel).canonicalize().ok()?;
    (canonical.starts_with(root) && canonical.is_file()).then(|| rel.to_str().map(str::to_owned))?
}
