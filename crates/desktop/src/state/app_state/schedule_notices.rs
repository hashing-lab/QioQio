use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use super::*;
use gpui_kit::AppContext as _;

const MAX_PROJECTS: usize = 16;
const MIN_PROBE_INTERVAL_MS: i64 = 30_000;
const MAX_README_BYTES: u64 = 1024 * 1024;

#[derive(Default)]
pub(crate) struct ScheduleNoticeState {
    in_flight: bool,
    last_probe_at_ms: i64,
    doc_baselines: HashMap<String, (String, u64)>,
}

impl ScheduleNoticeState {
    pub(crate) fn remove_project_baseline(&mut self, project_id: &str) {
        self.doc_baselines.remove(project_id);
    }
}

impl DesktopStore {
    pub(crate) fn push_schedule_failure_notice(&mut self, count: usize) {
        if !self.config.schedule_failure_notices || count == 0 { return }
        let locale = self.active_locale();
        self.push_toast(
            ToastLevel::Warning,
            tr(locale, "Schedule execution failed", "定时任务执行失败"),
            Some(match locale {
                Locale::ZhCn => format!("{count} 条失败记录。可在「定时任务 → 运行记录」查看。"),
                Locale::EnUs => format!("{count} failed. See Schedules → Run history."),
            }),
        );
    }

    pub(crate) fn observe_daemon_schedule_failures(&mut self, endpoint: Option<&str>, next: &[ScheduleRunRecord]) {
        if !self.config.schedule_failure_notices
            || endpoint.is_none()
            || endpoint != self.schedule_history_endpoint.as_deref()
        {
            return;
        }
        let previous: HashMap<_, _> = self.schedule_recent_runs.iter()
            .map(|record| ((record.schedule_id.as_str(), record.id.as_str()), record.status)).collect();
        let recent_terminal = self.schedule_recent_runs.iter().filter_map(|record| record.finished_at_ms).max();
        let count = next.iter().filter(|record| {
            if record.status != ScheduleRunStatus::Failed || record.finished_at_ms.is_none() { return false; }
            match previous.get(&(record.schedule_id.as_str(), record.id.as_str())) {
                Some(status) => *status != ScheduleRunStatus::Failed,
                None => recent_terminal.is_none_or(|time| record.finished_at_ms.is_some_and(|f| f > time)),
            }
        }).count();
        self.push_schedule_failure_notice(count);
    }

    pub(crate) fn toggle_readme_notice(&mut self, project_id: &str) {
        let ids = &mut self.config.readme_notice_projects;
        if ids.iter().any(|id| id == project_id) {
            ids.retain(|id| id != project_id);
        } else if ids.len() < MAX_PROJECTS {
            ids.push(project_id.to_owned());
        }
        self.schedule_notices.doc_baselines.remove(project_id);
        self.save_config();
    }
}

impl AppState {
    /// A bounded read-only event source. It never launches a turn, command, or network request.
    pub(crate) fn check_readme_notices_live(&mut self, cx: &mut Context<Self>) {
        if self.store.config.readme_notice_projects.is_empty() || self.store.schedule_notices.in_flight {
            return;
        }
        let now = Utc::now().timestamp_millis();
        let last = self.store.schedule_notices.last_probe_at_ms;
        if now >= last && now - last < MIN_PROBE_INTERVAL_MS { return; }
        let projects: Vec<_> = self.store.config.readme_notice_projects.iter().take(MAX_PROJECTS)
            .filter_map(|id| self.store.projects.iter().find(|p| &p.id == id
                && !p.is_remote() && !p.root_path.is_empty() && p.id != crate::domain::NO_PROJECT_ID))
            .map(|p| (p.id.clone(), p.root_path.clone())).collect();
        if projects.is_empty() { return; }
        self.store.schedule_notices.last_probe_at_ms = now;
        self.store.schedule_notices.in_flight = true;
        let task = cx.background_spawn(async move {
            projects.into_iter().map(|(id, root)| {
                let fingerprint = readme_fingerprint(Path::new(&root));
                (id, root, fingerprint)
            }).collect::<Vec<_>>()
        });
        cx.spawn(async move |weak, cx| {
            let results = task.await;
            let _ = weak.update(cx, |state, cx| {
                state.store.schedule_notices.in_flight = false;
                let mut count = 0;
                for (id, root, fingerprint) in results {
                    if !state.store.config.readme_notice_projects.contains(&id)
                        || !state.store.projects.iter().any(|p| p.id == id && !p.is_remote() && p.root_path == root)
                    {
                        continue;
                    }
                    let baselines = &mut state.store.schedule_notices.doc_baselines;
                    match fingerprint {
                        Some(value) => {
                            if baselines.insert(id, (root.clone(), value)).is_some_and(|old| old.0 == root && old.1 != value) {
                                count += 1;
                            }
                        }
                        None => { baselines.remove(&id); }
                    }
                }
                if count > 0 {
                    let locale = state.store.active_locale();
                    state.store.push_toast(ToastLevel::Info,
                        tr(locale, "Watched README changed", "监看的 README 已更新"),
                        Some(match locale {
                            Locale::ZhCn => format!("{count} 个项目的 README.md 内容变化，未执行任何任务。"),
                            Locale::EnUs => format!("README.md changed in {count} projects. No tasks were run."),
                        }));
                    cx.notify();
                }
            });
        }).detach();
    }
}

fn readme_fingerprint(root: &Path) -> Option<u64> {
    let root = root.canonicalize().ok()?;
    let candidate: PathBuf = root.join("README.md");
    let metadata = std::fs::symlink_metadata(&candidate).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_README_BYTES || candidate.canonicalize().ok()? != candidate {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(candidate).ok()?.take(MAX_README_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_README_BYTES { return None; }
    let mut hash = DefaultHasher::new();
    bytes.hash(&mut hash);
    Some(hash.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_readme_fingerprint_is_content_based_and_bounded() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("README.md");
        assert!(readme_fingerprint(root.path()).is_none());
        std::fs::write(&path, "one").unwrap();
        let original = readme_fingerprint(root.path()).unwrap();
        assert_eq!(readme_fingerprint(root.path()), Some(original));
        std::fs::write(&path, "two").unwrap();
        assert_ne!(readme_fingerprint(root.path()), Some(original));
        std::fs::write(&path, vec![0u8; MAX_README_BYTES as usize + 1]).unwrap();
        assert!(readme_fingerprint(root.path()).is_none());
    }
}
