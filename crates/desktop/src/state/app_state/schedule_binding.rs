//! Persistent-thread schedule binding, thread materialization, config sync, and lifecycle guards.

use std::path::Path;

use chrono::Utc;
use gpui_kit::Context;
use uuid::Uuid;

use crate::domain::{
    NO_PROJECT_ID, ScheduleSessionMode, ScheduledTask, SessionStatus, Thread, ThreadId,
    ThreadTitleSource, UpdateScheduleRequest, WorkMode, WorkspaceStrategy,
};
use crate::infra::service::AgentBackend;

use super::{AppState, DesktopStore};

impl DesktopStore {
    /// Returns unarchived single-agent threads eligible as persistent schedule targets.
    /// Multi-agent Rooms are excluded in V1.
    #[must_use]
    pub fn eligible_schedule_target_threads(&self, project_id: Option<&str>) -> Vec<&Thread> {
        let mut list: Vec<&Thread> = self
            .threads
            .iter()
            .filter(|t| {
                !t.archived
                    && !t.is_multi_agent_room()
                    && project_id
                        .filter(|pid| !pid.is_empty())
                        .is_none_or(|pid| t.project_id == pid)
            })
            .collect();
        list.sort_by(|a, b| {
            let a_active = self.active_thread_id.as_deref() == Some(a.id.as_str());
            let b_active = self.active_thread_id.as_deref() == Some(b.id.as_str());
            b_active
                .cmp(&a_active)
                .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
        });
        list
    }

    /// Returns all schedules bound to `thread_id`.
    #[must_use]
    pub fn schedules_bound_to_thread(&self, thread_id: &str) -> Vec<&ScheduledTask> {
        self.scheduled_tasks
            .iter()
            .filter(|task| {
                task.effective_session_mode() == ScheduleSessionMode::ReuseThread
                    && task.thread_id.as_deref() == Some(thread_id)
            })
            .collect()
    }

    /// Returns enabled schedules bound to `thread_id`.
    #[must_use]
    pub fn enabled_schedules_bound_to_thread(&self, thread_id: &str) -> Vec<&ScheduledTask> {
        self.schedules_bound_to_thread(thread_id)
            .into_iter()
            .filter(|task| task.enabled)
            .collect()
    }

    /// Returns the display title of the unarchived thread bound to `task`, if any.
    #[must_use]
    pub fn bound_thread_title_for_schedule(&self, task: &ScheduledTask) -> Option<String> {
        if task.effective_session_mode() != ScheduleSessionMode::ReuseThread {
            return None;
        }
        let tid = task.thread_id.as_deref()?;
        let thread = self.threads.iter().find(|t| t.id == tid && !t.archived)?;
        Some(thread.display_title(self.active_locale()).to_owned())
    }

    /// Navigates straight to a bound unarchived conversation from Schedules / Run History.
    pub fn open_schedule_thread(&mut self, thread_id: &str) -> bool {
        if !self
            .threads
            .iter()
            .any(|t| t.id == thread_id && !t.archived)
        {
            return false;
        }
        self.select_thread(thread_id);
        true
    }

    /// Creates a dedicated single-agent persistent thread for a scheduled task WITHOUT stealing
    /// `active_thread_id` focus or leaving the current page.
    #[allow(clippy::too_many_arguments)]
    pub fn create_dedicated_schedule_thread(
        &mut self,
        explicit_id: Option<String>,
        project_id: Option<&str>,
        title: &str,
        model_override: Option<&str>,
        profile_override: Option<&str>,
        backend_override: Option<AgentBackend>,
        work_mode: WorkMode,
    ) -> ThreadId {
        let proj_id = match project_id
            .filter(|pid| !pid.is_empty() && self.projects.iter().any(|p| p.id == *pid))
            .map(str::to_owned)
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

        let id = explicit_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("th-sched-{}", &Uuid::new_v4().to_string()[..8]));
        if proj_id == NO_PROJECT_ID {
            let _ = crate::infra::config::DesktopConfig::ensure_session_scratch_dir(&id);
        }
        let backend = backend_override.unwrap_or(self.active_agent_backend);
        let model_id = model_override
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if backend == AgentBackend::Native {
                    self.config.default_model_id.clone()
                } else {
                    self.effective_turn_model_id(&id, backend)
                }
            });
        let limit = self.known_model_context_limit(&model_id);
        let clean_title = title.trim();
        let resolved_title = if clean_title.is_empty() {
            "Scheduled Thread".to_owned()
        } else {
            clean_title.chars().take(60).collect()
        };
        let now_ms = Utc::now().timestamp_millis();
        let thread = Thread {
            id: id.clone(),
            project_id: proj_id,
            title: resolved_title,
            title_source: ThreadTitleSource::UserLocked,
            pinned: false,
            status: SessionStatus::Idle,
            work_mode,
            workspace_strategy: WorkspaceStrategy::Local,
            model_id,
            agent_backend: backend,
            reasoning_effort: self.config.default_reasoning_effort,
            context_used_tokens: 0,
            context_limit_tokens: limit,
            last_input_tokens: None,
            last_turn_input_tokens: None,
            active_context_tokens_est: None,
            pending_compaction_request_id: None,
            diff_added: 0,
            diff_removed: 0,
            updated_at: "just now".to_owned(),
            created_at_ms: now_ms,
            last_activity_ms: now_ms,
            pinned_at_ms: 0,
            archived: false,
            archived_at_ms: 0,
            unread: false,
            module_overrides: Default::default(),
            module_option_overrides: Default::default(),
            scenario_id: profile_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(crate::domain::normalize_desktop_scenario_id),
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
        self.thread_backends.insert(id.clone(), backend);
        self.refresh_db_stats();
        id
    }

    /// Materializes local `Thread` entries for `qioqiod` / CLI / AI-created dedicated persistent
    /// schedules (`th-sched-*`) that do not exist in Desktop yet, and reconciles `events.jsonl`
    /// projections for all bound persistent schedule threads.
    pub fn materialize_and_reconcile_schedule_threads(&mut self) -> usize {
        let tasks = self.scheduled_tasks.clone();
        let mut materialized = 0usize;
        let mut to_reconcile: Vec<(String, Option<String>)> = Vec::new();
        for task in &tasks {
            if task.effective_session_mode() != ScheduleSessionMode::ReuseThread {
                continue;
            }
            let Some(ref tid) = task.thread_id else {
                continue;
            };
            let exists = self.threads.iter().any(|t| t.id == *tid);
            if !exists && tid.starts_with("th-sched-") {
                let matched_proj = (!task.project_id.is_empty()
                    && self.projects.iter().any(|p| p.id == task.project_id))
                .then(|| task.project_id.clone())
                .or_else(|| {
                    task.project_root.as_deref().and_then(|root| {
                        let target = Path::new(root);
                        self.projects
                            .iter()
                            .find(|p| Path::new(&p.root_path) == target)
                            .map(|p| p.id.clone())
                    })
                });
                let backend = task
                    .executor
                    .as_deref()
                    .and_then(AgentBackend::from_alias)
                    .unwrap_or(AgentBackend::Native);
                let mode = match task.work_mode {
                    qioqio_contract::ScheduleWorkMode::Plan => WorkMode::Plan,
                    qioqio_contract::ScheduleWorkMode::Act => WorkMode::Act,
                    qioqio_contract::ScheduleWorkMode::Auto => WorkMode::Auto,
                    qioqio_contract::ScheduleWorkMode::FullAccess => WorkMode::FullAccess,
                };
                self.create_dedicated_schedule_thread(
                    Some(tid.clone()),
                    matched_proj.as_deref(),
                    &task.title,
                    task.model.as_deref(),
                    task.profile.as_deref(),
                    Some(backend),
                    mode,
                );
                materialized += 1;
            }
            if self.threads.iter().any(|t| t.id == *tid && !t.archived) {
                to_reconcile.push((tid.clone(), task.session_dir.clone()));
            }
        }
        if !self.config.use_in_memory_db {
            let mut seen = std::collections::HashSet::new();
            for (tid, explicit_dir) in to_reconcile {
                if !seen.insert(tid.clone()) {
                    continue;
                }
                if self.is_local_session_busy(&tid)
                    || self.compaction_in_flight.as_deref() == Some(tid.as_str())
                {
                    continue;
                }
                let sdir = explicit_dir
                    .as_deref()
                    .filter(|p| !p.trim().is_empty())
                    .map(std::path::PathBuf::from)
                    .filter(|p| p.join("events.jsonl").is_file())
                    .unwrap_or_else(|| self.thread_session_dir(&tid));
                self.reconcile_thread_projection_from_session_dir(&tid, &sdir);
            }
        }
        materialized
    }
}

impl AppState {
    /// Pauses any enabled schedules bound to threads that were just archived.
    pub fn pause_schedules_for_archived_threads(
        &mut self,
        thread_ids: &[ThreadId],
        cx: &mut Context<Self>,
    ) {
        let affected: Vec<String> = self
            .store
            .scheduled_tasks
            .iter()
            .filter(|task| {
                task.enabled
                    && task
                        .thread_id
                        .as_ref()
                        .is_some_and(|tid| thread_ids.contains(tid))
            })
            .map(|task| task.id.clone())
            .collect();
        for sid in affected {
            self.update_schedule_live(
                sid,
                UpdateScheduleRequest {
                    enabled: Some(false),
                    ..UpdateScheduleRequest::default()
                },
                cx,
            );
        }
    }

    /// Pauses and unbinds schedules whose bound threads were permanently deleted.
    pub fn pause_and_unbind_schedules_for_deleted_threads(
        &mut self,
        thread_ids: &[ThreadId],
        cx: &mut Context<Self>,
    ) {
        let affected: Vec<String> = self
            .store
            .scheduled_tasks
            .iter()
            .filter(|task| {
                task.thread_id
                    .as_ref()
                    .is_some_and(|tid| thread_ids.contains(tid))
            })
            .map(|task| task.id.clone())
            .collect();
        for sid in affected {
            self.update_schedule_live(
                sid,
                UpdateScheduleRequest {
                    enabled: Some(false),
                    thread_id: Some(None),
                    session_dir: Some(None),
                    ..UpdateScheduleRequest::default()
                },
                cx,
            );
        }
    }

    /// Synchronizes model, agent backend (`executor`), and scenario (`profile`) from `thread_id`
    /// into every `ReuseThread` schedule bound to it so online Desktop and offline `qioqiod` runs
    /// stay strictly consistent while preserving each schedule's independent `work_mode`.
    pub fn sync_bound_schedules_from_thread(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        let Some(thread) = self
            .store
            .threads
            .iter()
            .find(|t| t.id == thread_id && !t.archived && !t.is_multi_agent_room())
            .cloned()
        else {
            return;
        };
        let next_model = (!thread.model_id.trim().is_empty()).then(|| thread.model_id.clone());
        let next_profile = thread.scenario_id.clone();
        let next_executor = self
            .store
            .thread_agent_backend(thread_id)
            .executor_flag()
            .map(str::to_owned);

        let updates: Vec<String> = self
            .store
            .scheduled_tasks
            .iter()
            .filter(|task| {
                task.effective_session_mode() == ScheduleSessionMode::ReuseThread
                    && task.thread_id.as_deref() == Some(thread_id)
                    && (task.model != next_model
                        || task.profile != next_profile
                        || task.executor != next_executor)
            })
            .map(|task| task.id.clone())
            .collect();

        for sid in updates {
            self.update_schedule_live(
                sid,
                UpdateScheduleRequest {
                    model: Some(next_model.clone()),
                    profile: Some(next_profile.clone()),
                    executor: Some(next_executor.clone()),
                    ..UpdateScheduleRequest::default()
                },
                cx,
            );
        }
    }

    /// Automatically compacts a persistent scheduled thread after a successful scheduled run
    /// when its estimated active context crosses the 70% window (or 60k fallback) threshold.
    pub(crate) fn maybe_auto_compact_schedule_thread(
        &mut self,
        thread_id: &str,
        schedule_id: &str,
        cx: &mut Context<Self>,
    ) {
        let is_reuse = self.store.scheduled_tasks.iter().any(|task| {
            task.id == schedule_id
                && task.effective_session_mode() == ScheduleSessionMode::ReuseThread
                && task.thread_id.as_deref() == Some(thread_id)
        });
        if !is_reuse {
            return;
        }
        let Some((est_tokens, window_limit)) = self
            .store
            .threads
            .iter()
            .find(|t| t.id == thread_id && !t.archived)
            .and_then(|t| {
                t.active_context_tokens_est
                    .map(|est| (est, (t.context_limit_tokens > 0).then_some(t.context_limit_tokens)))
            })
        else {
            return;
        };
        let threshold = std::env::var("QIOQIO_SCHEDULE_AUTO_COMPACT_THRESHOLD")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or_else(|| crate::domain::schedule_auto_compact_threshold_tokens(window_limit));
        if est_tokens < threshold {
            return;
        }
        let cap = self.store.compaction_capability_for_thread(thread_id);
        if cap.support != crate::state::CompactionSupport::Supported || !cap.can_run_now {
            return;
        }
        let target = crate::domain::schedule_auto_compact_target_tokens(threshold);
        self.request_context_compaction_for_thread(thread_id.to_owned(), Some(target), cx);
    }
}

#[cfg(test)]
#[path = "schedule_binding_tests.rs"]
mod tests;
