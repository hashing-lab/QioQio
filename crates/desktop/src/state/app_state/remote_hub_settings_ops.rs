//! Wave 3 Schedules & Settings Center projection and Admin-only non-intrusive mutation handlers
//! for Mobile & Browser Remote Hub.

use std::collections::HashMap;

use chrono::Utc;
use gpui_kit::Context;
use uuid::Uuid;
use qioqio_contract::{
    CreateScheduleRequest, ScheduleRunRecord, ScheduleTrigger, ScheduleWorkMode, ScheduledTask,
    UpdateScheduleRequest,
};
use qioqio_daemon::{
    DaemonError, DaemonResult, RemoteEnvCheckItem, RemoteModuleSummary, RemoteProviderSummary,
    RemoteScheduleAction, RemoteScheduleItem, RemoteScheduleRunItem, RemoteSettingsOverview,
    RemoteSkillSummary, RemoteUpsertScheduleRequest,
};

use crate::domain::{
    ModuleScope, format_local_datetime_full, is_known_module_id,
};
use crate::infra::env_check::is_forbidden_abuse_provider_id;
use crate::state::DesktopStore;

use super::remote_hub_catalog::{build_remote_host_catalog, resolve_thread_workdir};
use super::{AppState, ScheduleTriggerKind, local_tz_offset_secs};

fn project_schedule_item(task: &ScheduledTask) -> RemoteScheduleItem {
    let (trigger_kind, trigger_expr) = match &task.trigger {
        ScheduleTrigger::Once { run_at_ms } => (
            "once".to_owned(),
            format_local_datetime_full(*run_at_ms, task.tz_offset_secs),
        ),
        ScheduleTrigger::Interval { every_secs } => {
            let expr = if every_secs % 3600 == 0 {
                format!("{}h", every_secs / 3600)
            } else if every_secs % 60 == 0 {
                format!("{}m", every_secs / 60)
            } else {
                format!("{every_secs}s")
            };
            ("interval".to_owned(), expr)
        }
        ScheduleTrigger::Cron { expr } => ("cron".to_owned(), expr.clone()),
    };
    let work_mode = match task.work_mode {
        ScheduleWorkMode::Act => "act",
        ScheduleWorkMode::Plan => "plan",
        ScheduleWorkMode::Auto => "auto",
        ScheduleWorkMode::FullAccess => "full_access",
    };
    RemoteScheduleItem {
        id: task.id.clone(),
        title: task.title.clone(),
        prompt: task.prompt.clone(),
        trigger_kind,
        trigger_expr,
        project_id: task.project_id.clone(),
        thread_id: task.thread_id.clone(),
        work_mode: work_mode.to_owned(),
        enabled: task.enabled,
        last_status: format!("{:?}", task.last_status).to_ascii_lowercase(),
        last_error: task.last_error.clone(),
        run_count: task.run_count,
        max_runs: task.max_runs,
        next_run_at_ms: task.next_run_at_ms,
        last_run_at_ms: task.last_run_at_ms,
    }
}

fn project_schedule_run(
    rec: &ScheduleRunRecord,
    titles: &HashMap<&str, &str>,
) -> RemoteScheduleRunItem {
    RemoteScheduleRunItem {
        run_id: rec.id.clone(),
        schedule_id: rec.schedule_id.clone(),
        schedule_title: titles
            .get(rec.schedule_id.as_str())
            .copied()
            .unwrap_or("")
            .to_owned(),
        status: format!("{:?}", rec.status).to_ascii_lowercase(),
        started_at_ms: rec.started_at_ms,
        finished_at_ms: rec.finished_at_ms,
        summary: rec.summary.clone().unwrap_or_default(),
        error: rec.error.clone(),
    }
}

pub(crate) fn project_schedules_snapshot(
    store: &DesktopStore,
) -> (Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>) {
    let schedules: Vec<RemoteScheduleItem> = store
        .scheduled_tasks
        .iter()
        .map(project_schedule_item)
        .collect();
    let titles: HashMap<&str, &str> = store
        .scheduled_tasks
        .iter()
        .map(|s| (s.id.as_str(), s.title.as_str()))
        .collect();
    let mut all_runs: Vec<&ScheduleRunRecord> = store
        .visible_daemon_schedule_history()
        .iter()
        .chain(store.schedule_local_recent_runs.iter())
        .collect();
    all_runs.sort_by_key(|a| std::cmp::Reverse(a.started_at_ms));
    let mut seen = std::collections::HashSet::new();
    let recent_runs: Vec<RemoteScheduleRunItem> = all_runs
        .into_iter()
        .filter(|r| seen.insert(r.id.as_str()))
        .take(50)
        .map(|r| project_schedule_run(r, &titles))
        .collect();
    (schedules, recent_runs)
}

pub(crate) fn project_settings_overview(store: &DesktopStore) -> RemoteSettingsOverview {
    let locale = store.active_locale();
    let catalog = build_remote_host_catalog(store);

    let providers: Vec<RemoteProviderSummary> = store
        .live_providers
        .iter()
        .filter(|p| {
            !is_forbidden_abuse_provider_id(&p.id) && !is_forbidden_abuse_provider_id(&p.name)
        })
        .map(|p| RemoteProviderSummary {
            id: p.id.clone(),
            name: p.name.clone(),
            protocol: p.protocol.clone(),
            base_url: p.base_url.clone(),
            enabled: p.enabled,
            key_stored: p.key_stored,
            health: p.health.clone(),
            model_count: p.discovered_models.as_ref().map_or(0, Vec::len),
        })
        .collect();

    let skills: Vec<RemoteSkillSummary> = store
        .local_skills
        .iter()
        .map(|s| RemoteSkillSummary {
            name: s.name.clone(),
            description: s.description.clone(),
            source: s.source_label.clone(),
        })
        .collect();

    let modules: Vec<RemoteModuleSummary> = store
        .resolve_modules_for_context(ModuleScope::Global, None, None)
        .into_iter()
        .map(|m| RemoteModuleSummary {
            id: m.spec.id.to_owned(),
            label: format!("{} · {}", m.spec.code, m.spec.title_for(locale)),
            description: match locale {
                crate::i18n::Locale::EnUs => m.spec.desc_en.to_owned(),
                crate::i18n::Locale::ZhCn => m.spec.desc_zh.to_owned(),
            },
            enabled: m.effective,
            overridden: m.is_overridden_in_scope,
        })
        .collect();

    let (env_checked_at, env_checks) = store
        .env_check_report
        .as_ref()
        .map(|rep| {
            let items = rep
                .items
                .iter()
                .map(|i| RemoteEnvCheckItem {
                    id: i.id.clone(),
                    category: format!("{:?}", i.category).to_ascii_lowercase(),
                    title: i.title.clone(),
                    severity: format!("{:?}", i.severity).to_ascii_lowercase(),
                    detail: i.detail.clone(),
                })
                .collect();
            (rep.checked_at.clone(), items)
        })
        .unwrap_or_default();

    RemoteSettingsOverview {
        providers,
        agents: catalog.agents,
        skills,
        modules,
        env_checked_at,
        env_checks,
        paired_devices: Vec::new(),
        pending_pairings: Vec::new(),
    }
}

fn parse_schedule_work_mode(raw: Option<&str>) -> ScheduleWorkMode {
    match raw.unwrap_or("act").trim().to_ascii_lowercase().as_str() {
        "plan" => ScheduleWorkMode::Plan,
        "auto" => ScheduleWorkMode::Auto,
        "full_access" | "full-access" | "fullaccess" | "yolo" => ScheduleWorkMode::FullAccess,
        _ => ScheduleWorkMode::Act,
    }
}

impl AppState {
    pub(super) fn execute_remote_upsert_schedule(
        &mut self,
        req: RemoteUpsertScheduleRequest,
        reply: tokio::sync::oneshot::Sender<
            DaemonResult<(Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>)>,
        >,
        cx: &mut Context<Self>,
    ) {
        let prompt = req.prompt.trim().to_owned();
        if prompt.is_empty() {
            let _ = reply.send(Err(DaemonError::InvalidTarget(
                "schedule prompt must not be empty".to_owned(),
            )));
            return;
        }
        let title = if req.title.trim().is_empty() {
            prompt.chars().take(40).collect()
        } else {
            req.title.trim().chars().take(120).collect()
        };
        let trigger_kind = match req.trigger_kind.trim().to_ascii_lowercase().as_str() {
            "once" => ScheduleTriggerKind::Once,
            "cron" => ScheduleTriggerKind::Cron,
            _ => ScheduleTriggerKind::Interval,
        };
        let now_ms = Utc::now().timestamp_millis();
        let tz = local_tz_offset_secs();
        let trigger =
            match DesktopStore::parse_draft_trigger(trigger_kind, &req.trigger_expr, now_ms, tz) {
                Ok(t) => t,
                Err(err) => {
                    let _ = reply.send(Err(DaemonError::InvalidTarget(err)));
                    return;
                }
            };
        let work_mode = parse_schedule_work_mode(req.work_mode.as_deref());

        let target_thread = req
            .thread_id
            .as_deref()
            .and_then(|tid| self.store.threads.iter().find(|t| t.id == tid));
        let project_id = req
            .project_id
            .clone()
            .or_else(|| target_thread.map(|t| t.project_id.clone()))
            .or_else(|| self.store.projects.first().map(|p| p.id.clone()))
            .unwrap_or_default();
        let project_root = target_thread
            .and_then(|t| resolve_thread_workdir(&self.store, t))
            .map(|p| p.display().to_string())
            .or_else(|| {
                self.store
                    .projects
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| p.root_path.clone())
            });
        let session_dir = req
            .thread_id
            .as_deref()
            .map(|tid| self.store.thread_session_dir(tid).display().to_string());

        let online_gateway = self.store.http_client.gateway_config().is_some();
        if let Some(existing_id) = req.id.filter(|s| !s.trim().is_empty()) {
            let upd = UpdateScheduleRequest {
                title: Some(title),
                prompt: Some(prompt),
                trigger: Some(trigger),
                work_mode: Some(work_mode),
                enabled: Some(req.enabled),
                tz_offset_secs: Some(tz),
                max_runs: Some(req.max_runs),
                thread_id: Some(req.thread_id),
                project_root: Some(project_root),
                session_dir: Some(session_dir),
                ..UpdateScheduleRequest::default()
            };
            if online_gateway {
                let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
                let (tx, rx) = tokio::sync::oneshot::channel();
                let id_req = existing_id.clone();
                let upd_req = upd.clone();
                rt.spawn(async move {
                    let _ = tx.send(client.update_schedule(&id_req, &upd_req).await);
                });
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    let res = rx.await;
                    let mut reply = Some(reply);
                    let _ = weak.update(cx, |this, cx| {
                        let out = match res {
                            Ok(Ok(updated)) => {
                                this.store.cache_authoritative_schedule(updated);
                                if let Some(ref hub) = this.store.desktop_remote_hub {
                                    hub.bridge.sync_from_store(&this.store);
                                }
                                Ok(project_schedules_snapshot(&this.store))
                            }
                            Ok(Err(err)) => Err(DaemonError::Backend(err.to_string())),
                            Err(_) => Err(DaemonError::Backend(
                                "schedule update channel dropped".to_owned(),
                            )),
                        };
                        cx.notify();
                        if let Some(tx) = reply.take() {
                            let _ = tx.send(out);
                        }
                    });
                    if let Some(tx) = reply {
                        let _ = tx.send(Err(DaemonError::Backend(
                            "desktop actor unavailable".to_owned(),
                        )));
                    }
                })
                .detach();
                return;
            }
            self.update_schedule_live(existing_id, upd, cx);
        } else {
            let create_req = CreateScheduleRequest {
                id: Some(format!("sched-{}", Uuid::new_v4())),
                project_id,
                project_root,
                thread_id: req.thread_id,
                session_dir,
                session_mode: None,
                title,
                prompt,
                trigger,
                work_mode,
                enabled: req.enabled,
                tz_offset_secs: tz,
                max_runs: req.max_runs,
                model: target_thread
                    .map(|t| t.model_id.clone())
                    .filter(|m| !m.trim().is_empty()),
                provider: None,
                profile: target_thread.and_then(|t| t.scenario_id.clone()),
                executor: target_thread
                    .and_then(|t| t.agent_backend.executor_flag().map(str::to_owned)),
                max_retries: 0,
                retry_backoff_secs: None,
                webhook_url: None,
            };
            if online_gateway {
                let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
                let (tx, rx) = tokio::sync::oneshot::channel();
                let req_clone = create_req.clone();
                rt.spawn(async move {
                    let _ = tx.send(client.create_schedule(&req_clone).await);
                });
                let weak = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    let res = rx.await;
                    let mut reply = Some(reply);
                    let _ = weak.update(cx, |this, cx| {
                        let out = match res {
                            Ok(Ok(created)) => {
                                this.store.cache_authoritative_schedule(created);
                                if let Some(ref hub) = this.store.desktop_remote_hub {
                                    hub.bridge.sync_from_store(&this.store);
                                }
                                Ok(project_schedules_snapshot(&this.store))
                            }
                            Ok(Err(err)) => Err(DaemonError::Backend(err.to_string())),
                            Err(_) => Err(DaemonError::Backend(
                                "schedule create channel dropped".to_owned(),
                            )),
                        };
                        cx.notify();
                        if let Some(tx) = reply.take() {
                            let _ = tx.send(out);
                        }
                    });
                    if let Some(tx) = reply {
                        let _ = tx.send(Err(DaemonError::Backend(
                            "desktop actor unavailable".to_owned(),
                        )));
                    }
                })
                .detach();
                return;
            }
            self.create_schedule_live(create_req, cx);
        }

        if let Some(ref hub) = self.store.desktop_remote_hub {
            hub.bridge.sync_from_store(&self.store);
        }
        cx.notify();
        let _ = reply.send(Ok(project_schedules_snapshot(&self.store)));
    }

    pub(super) fn execute_remote_schedule_action(
        &mut self,
        schedule_id: &str,
        action: RemoteScheduleAction,
        reply: tokio::sync::oneshot::Sender<
            DaemonResult<(Vec<RemoteScheduleItem>, Vec<RemoteScheduleRunItem>)>,
        >,
        cx: &mut Context<Self>,
    ) {
        let Some(current_enabled) = self
            .store
            .scheduled_tasks
            .iter()
            .find(|s| s.id == schedule_id)
            .map(|s| s.enabled)
        else {
            let _ = reply.send(Err(DaemonError::InvalidTarget(format!(
                "schedule '{schedule_id}' not found"
            ))));
            return;
        };
        if let Some(gateway) = self.store.http_client.gateway_config() {
            let endpoint = gateway.base_url.trim_end_matches('/').to_owned();
            let (rt, client) = (self.store.runtime.clone(), self.store.http_client.clone());
            let target = schedule_id.to_owned();
            let weak = cx.entity().downgrade();
            match action {
                RemoteScheduleAction::ToggleEnabled => {
                    let upd = UpdateScheduleRequest {
                        enabled: Some(!current_enabled),
                        ..UpdateScheduleRequest::default()
                    };
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    rt.spawn(async move {
                        let _ = tx.send(client.update_schedule(&target, &upd).await);
                    });
                    cx.spawn(async move |_, cx| {
                        let res = rx.await;
                        let mut reply = Some(reply);
                        let _ = weak.update(cx, |this, cx| {
                            let out = match res {
                                Ok(Ok(updated)) => {
                                    this.store.cache_authoritative_schedule(updated);
                                    if let Some(ref hub) = this.store.desktop_remote_hub {
                                        hub.bridge.sync_from_store(&this.store);
                                    }
                                    Ok(project_schedules_snapshot(&this.store))
                                }
                                Ok(Err(err)) => Err(DaemonError::Backend(err.to_string())),
                                Err(_) => Err(DaemonError::Backend(
                                    "schedule toggle channel dropped".to_owned(),
                                )),
                            };
                            cx.notify();
                            if let Some(tx) = reply.take() {
                                let _ = tx.send(out);
                            }
                        });
                        if let Some(tx) = reply {
                            let _ = tx.send(Err(DaemonError::Backend(
                                "desktop actor unavailable".to_owned(),
                            )));
                        }
                    })
                    .detach();
                    return;
                }
                RemoteScheduleAction::Delete => {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let target_del = target.clone();
                    rt.spawn(async move {
                        let _ = tx.send(client.delete_schedule(&target_del).await);
                    });
                    cx.spawn(async move |_, cx| {
                        let res = rx.await;
                        let mut reply = Some(reply);
                        let _ = weak.update(cx, |this, cx| {
                            let out = match res {
                                Ok(Ok(())) => {
                                    this.store.remove_local_schedule(&target);
                                    if let Some(ref hub) = this.store.desktop_remote_hub {
                                        hub.bridge.sync_from_store(&this.store);
                                    }
                                    Ok(project_schedules_snapshot(&this.store))
                                }
                                Ok(Err(err)) => Err(DaemonError::Backend(err.to_string())),
                                Err(_) => Err(DaemonError::Backend(
                                    "schedule delete channel dropped".to_owned(),
                                )),
                            };
                            cx.notify();
                            if let Some(tx) = reply.take() {
                                let _ = tx.send(out);
                            }
                        });
                        if let Some(tx) = reply {
                            let _ = tx.send(Err(DaemonError::Backend(
                                "desktop actor unavailable".to_owned(),
                            )));
                        }
                    })
                    .detach();
                    return;
                }
                RemoteScheduleAction::RunNow => {
                    if let Some(sched_client) =
                        self.store.http_client.for_schedule_endpoint(&endpoint)
                    {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        rt.spawn(async move {
                            let _ = tx.send(sched_client.run_schedule_now(&target).await);
                        });
                        cx.spawn(async move |_, cx| {
                            let res = rx.await;
                            let mut reply = Some(reply);
                            let _ = weak.update(cx, |this, cx| {
                                let out = match res {
                                    Ok(Ok((triggered, dispatched_by))) => {
                                        this.store.cache_authoritative_schedule(triggered.clone());
                                        if dispatched_by == "desktop" {
                                            this.dispatch_claimed_schedule(triggered, cx);
                                        }
                                        if let Some(ref hub) = this.store.desktop_remote_hub {
                                            hub.bridge.sync_from_store(&this.store);
                                        }
                                        Ok(project_schedules_snapshot(&this.store))
                                    }
                                    Ok(Err(err)) => Err(DaemonError::Backend(err.to_string())),
                                    Err(_) => Err(DaemonError::Backend(
                                        "schedule run channel dropped".to_owned(),
                                    )),
                                };
                                cx.notify();
                                if let Some(tx) = reply.take() {
                                    let _ = tx.send(out);
                                }
                            });
                            if let Some(tx) = reply {
                                let _ = tx.send(Err(DaemonError::Backend(
                                    "desktop actor unavailable".to_owned(),
                                )));
                            }
                        })
                        .detach();
                        return;
                    }
                }
            }
        }
        match action {
            RemoteScheduleAction::ToggleEnabled => {
                self.toggle_schedule_enabled_live(schedule_id.to_owned(), cx);
            }
            RemoteScheduleAction::RunNow => {
                self.run_schedule_now_live(schedule_id.to_owned(), cx);
            }
            RemoteScheduleAction::Delete => {
                self.delete_schedule_live(schedule_id.to_owned(), cx);
            }
        }
        if let Some(ref hub) = self.store.desktop_remote_hub {
            hub.bridge.sync_from_store(&self.store);
        }
        cx.notify();
        let _ = reply.send(Ok(project_schedules_snapshot(&self.store)));
    }

    pub(super) fn execute_remote_toggle_module(
        &mut self,
        module_id: &str,
        scope: Option<String>,
        project_id: Option<String>,
        thread_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> DaemonResult<RemoteSettingsOverview> {
        if !is_known_module_id(module_id) {
            return Err(DaemonError::InvalidTarget(format!(
                "unknown module '{module_id}'"
            )));
        }
        let parsed_scope = match scope
            .as_deref()
            .unwrap_or("global")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "project" => ModuleScope::Project,
            "session" => ModuleScope::Session,
            _ => ModuleScope::Global,
        };
        self.store.toggle_module_override(
            parsed_scope,
            project_id.as_deref(),
            thread_id.as_deref(),
            module_id,
        );
        if let Some(ref hub) = self.store.desktop_remote_hub {
            hub.bridge.sync_from_store(&self.store);
        }
        cx.notify();
        Ok(project_settings_overview(&self.store))
    }
}
