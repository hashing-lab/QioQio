//! Mutual-exclusion Mission scheduler, two-tier budget enforcement, hot/cold pause & resume,
//! hot steering, event-driven wakeups, and Clean-Epoch handoff orchestration.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use qioqio_core::{SessionId, SessionStatus};
use serde_json::json;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinHandle;

use crate::error::{DaemonError, DaemonResult};
use crate::multi_session::MultiSessionManager;
use crate::webhook::{WebhookDispatcher, WebhookPayload};

use super::lifecycle::{
    MissionAdvisorHook, MissionUnitExecutor, UnitLaunchContext, UnitLaunchMode, UnitRunOutcome,
    UnitTerminationReason, prepare_clean_epoch_handoff_for_slots,
};
use super::store::{BudgetDebitOutcome, MissionQueueStore};
use super::{
    CloudWorkerTaskSummary, EnqueueMissionRequest, EnqueueUnitRequest, MissionControlAction,
    MissionControlHandler, MissionControlRequest, MissionNotification, MissionRecord,
    MissionStatus, MissionSummarySnapshot, MissionUnitRecord, PauseStateSignal, UnitStatus, now_ms,
};

pub type CloudTasksProvider = Arc<dyn Fn() -> Vec<CloudWorkerTaskSummary> + Send + Sync>;

/// Configuration for [`MissionScheduler`].
#[derive(Clone, Default)]
pub struct MissionSchedulerConfig {
    pub untrusted_repo: bool,
    pub release_lock_wait_timeout: Option<Duration>,
}

struct ActiveUnitHandle {
    pause_tx: watch::Sender<PauseStateSignal>,
    done_notify: Arc<Notify>,
    join: JoinHandle<()>,
}

/// Coordinates Mission Queue execution, `resource_lock` mutual exclusion, two-tier budgets,
/// hot/cold suspend & resume, hot steering, and event-driven Main Thread / Desktop notifications.
pub struct MissionScheduler {
    store: Arc<MissionQueueStore>,
    executor: Arc<dyn MissionUnitExecutor>,
    config: MissionSchedulerConfig,
    advisor: Option<Arc<dyn MissionAdvisorHook>>,
    multi_session: Option<Arc<MultiSessionManager>>,
    webhook: Option<WebhookDispatcher>,
    cloud_tasks_provider: Option<CloudTasksProvider>,
    control_host: Mutex<Option<Arc<crate::server::DaemonSessionHost>>>,
    notify_tx: broadcast::Sender<MissionNotification>,
    active_units: Mutex<HashMap<String, ActiveUnitHandle>>,
}

impl std::fmt::Debug for MissionScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MissionScheduler")
            .field("store", &self.store)
            .finish()
    }
}

impl MissionScheduler {
    /// Creates a new scheduler backed by `store` and `executor`.
    pub fn new(
        store: Arc<MissionQueueStore>,
        executor: Arc<dyn MissionUnitExecutor>,
        config: MissionSchedulerConfig,
    ) -> Arc<Self> {
        let (notify_tx, _) = broadcast::channel(256);
        Arc::new(Self {
            store,
            executor,
            config,
            advisor: None,
            multi_session: None,
            webhook: None,
            cloud_tasks_provider: None,
            control_host: Mutex::new(None),
            notify_tx,
            active_units: Mutex::new(HashMap::new()),
        })
    }

    /// Registers the standalone `mission-control.sock` host so `publish_snapshot` pushes live
    /// [`MissionSummarySnapshot`] updates to clients attached without an interactive chat session.
    pub fn attach_control_host(&self, host: Arc<crate::server::DaemonSessionHost>) {
        if let Ok(mut guard) = self.control_host.lock() {
            *guard = Some(host);
        }
    }

    pub fn with_advisor(mut self, advisor: Arc<dyn MissionAdvisorHook>) -> Self {
        self.advisor = Some(advisor);
        self
    }

    pub fn with_multi_session(mut self, mgr: Arc<MultiSessionManager>) -> Self {
        self.multi_session = Some(mgr);
        self
    }

    pub fn with_webhook(mut self, webhook: WebhookDispatcher) -> Self {
        self.webhook = Some(webhook);
        self
    }

    pub fn with_cloud_tasks_provider(mut self, provider: CloudTasksProvider) -> Self {
        self.cloud_tasks_provider = Some(provider);
        self
    }

    #[must_use]
    pub fn store(&self) -> &Arc<MissionQueueStore> {
        &self.store
    }

    /// Subscribes to event-driven [`MissionNotification`] wakeups (zero busy polling).
    pub fn subscribe_notifications(&self) -> broadcast::Receiver<MissionNotification> {
        self.notify_tx.subscribe()
    }

    fn current_cloud_tasks(&self) -> Vec<CloudWorkerTaskSummary> {
        self.cloud_tasks_provider
            .as_ref()
            .map(|p| p())
            .unwrap_or_default()
    }

    /// Builds and broadcasts a fresh [`MissionSummarySnapshot`] to attached sessions + subscribers.
    pub async fn publish_snapshot(&self, mission_id: Option<&str>) -> Option<MissionSummarySnapshot> {
        let snap = self
            .store
            .snapshot(mission_id, self.current_cloud_tasks())
            .ok()
            .flatten()?;
        if let Some(mgr) = &self.multi_session {
            mgr.publish_mission_summary_all(&snap).await;
        }
        let extra_host = self.control_host.lock().ok().and_then(|g| g.clone());
        if let Some(host) = extra_host {
            host.publish_mission_summary(snap.clone());
        }
        Some(snap)
    }

    fn emit_notification(
        self: &Arc<Self>,
        notification: MissionNotification,
        snapshot: Option<MissionSummarySnapshot>,
        trigger_advisor: bool,
    ) {
        let _ = self.notify_tx.send(notification.clone());
        if trigger_advisor
            && let (Some(advisor), Some(snap)) = (self.advisor.as_ref(), snapshot)
        {
            let advisor = Arc::clone(advisor);
            tokio::spawn(async move {
                if let Err(err) = advisor.on_milestone(notification, snap).await {
                    tracing::warn!(error = %err, "mission advisor hook failed");
                }
            });
        }
    }

    fn fire_webhook(&self, mission_id: &str, event_type: &str, status: SessionStatus, summary: String) {
        if let Some(dispatcher) = &self.webhook {
            dispatcher.spawn_notify(WebhookPayload {
                event_type: event_type.to_owned(),
                session_id: SessionId::from_string(mission_id),
                status,
                summary,
                pending_hitl: None,
                timestamp: Utc::now(),
            });
        }
    }

    /// Enqueues a Mission and immediately dispatches ready units up to `max_slots`.
    pub async fn enqueue_and_start(
        self: &Arc<Self>,
        req: EnqueueMissionRequest,
    ) -> DaemonResult<(MissionRecord, Vec<MissionUnitRecord>)> {
        let (mission, units) = self.store.enqueue_mission(req)?;
        let _ = self.tick_mission(&mission.mission_id).await?;
        let snap = self.publish_snapshot(Some(&mission.mission_id)).await;
        if let Some(s) = snap {
            let _ = s;
        }
        let refreshed = self
            .store
            .get_mission(&mission.mission_id)?
            .unwrap_or(mission);
        Ok((refreshed, units))
    }

    /// Enqueues a unit onto an existing Mission and dispatches ready slots if available.
    pub async fn enqueue_unit_and_tick(
        self: &Arc<Self>,
        mission_id: &str,
        req: EnqueueUnitRequest,
    ) -> DaemonResult<MissionUnitRecord> {
        let unit = self.store.enqueue_unit(mission_id, req)?;
        let _ = self.tick_mission(mission_id).await?;
        let _ = self.publish_snapshot(Some(mission_id)).await;
        Ok(unit)
    }

    /// Recovers any units left `Running` or hot-`Paused` in SQLite after a `qioqiod` restart
    /// by marking them `Suspended` and re-dispatching active missions.
    pub async fn recover_interrupted_missions(self: &Arc<Self>) -> DaemonResult<usize> {
        let missions = self.store.list_missions()?;
        let mut resumed_missions = 0usize;
        for mission in missions {
            let units = self.store.list_units(&mission.mission_id)?;
            for unit in units {
                if matches!(unit.status, UnitStatus::Running | UnitStatus::Paused) {
                    let already_live = self
                        .active_units
                        .lock()
                        .ok()
                        .is_some_and(|guard| guard.contains_key(&unit.unit_id));
                    if already_live {
                        continue;
                    }
                    let _ = self.store.transition_unit(
                        &unit.unit_id,
                        UnitStatus::Suspended,
                        false,
                        "paused",
                        json!({ "reason": "daemon_restart_recovery", "release_lock": true }),
                    );
                }
            }
            if matches!(mission.status, MissionStatus::Running | MissionStatus::Pending) {
                let dispatched = self.tick_mission(&mission.mission_id).await?;
                if !dispatched.is_empty() {
                    resumed_missions = resumed_missions.saturating_add(1);
                }
            }
        }
        Ok(resumed_missions)
    }

    fn tick_mission_boxed(
        self: &Arc<Self>,
        mission_id: &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = DaemonResult<Vec<MissionUnitRecord>>> + Send + 'static>,
    > {
        let this = Arc::clone(self);
        let mid = mission_id.to_owned();
        Box::pin(async move { this.tick_mission(&mid).await })
    }

    /// Claims and spawns ready units for `mission_id` while slots and `resource_lock` permit.
    pub async fn tick_mission(
        self: &Arc<Self>,
        mission_id: &str,
    ) -> DaemonResult<Vec<MissionUnitRecord>> {
        let mut dispatched = Vec::new();
        while let Some(unit) = self.store.claim_next_ready_unit(mission_id)? {
            let Some(mission) = self.store.get_mission(mission_id)? else {
                break;
            };
            if let Err(err) = self.spawn_claimed_unit(mission, unit.clone()).await {
                // Roll back claimed unit out of `Running` so it never leaks slots/resource_lock.
                let _ = self.store.transition_unit(
                    &unit.unit_id,
                    UnitStatus::Failed,
                    true,
                    "failed",
                    json!({ "error": format!("pre-spawn failure: {err}") }),
                );
                let _ = self.store.reconcile_mission_completion(mission_id);
                let _ = self.publish_snapshot(Some(mission_id)).await;
                return Err(err);
            }
            dispatched.push(unit);
        }
        Ok(dispatched)
    }

    async fn spawn_claimed_unit(
        self: &Arc<Self>,
        mission: MissionRecord,
        unit: MissionUnitRecord,
    ) -> DaemonResult<()> {
        let pending_steer = self.store.consume_pending_steer(&unit.unit_id)?;
        let effective_prompt = match pending_steer.as_deref() {
            Some(steer) if !steer.trim().is_empty() => {
                format!("{}\n\n<steering>\n{}\n</steering>", unit.prompt, steer.trim())
            }
            _ => unit.prompt.clone(),
        };

        let unit_root = self
            .store
            .sessions_root_dir()
            .join(&mission.mission_id)
            .join(&unit.unit_id)
            .join(format!("epoch-{}", unit.epoch));
        let session_dir = unit
            .session_dir
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or(unit_root);
        std::fs::create_dir_all(&session_dir)?;

        let existing_events_log = unit
            .events_log_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        let resolved_events_log = existing_events_log
            .clone()
            .or_else(|| unit.events_log_path.as_deref().map(PathBuf::from))
            .unwrap_or_else(|| session_dir.join("events.jsonl"));
        let resolved_radix_state = unit
            .radix_state_path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| session_dir.join("radix_state.json"));
        let resolved_session_id = unit
            .session_id
            .clone()
            .unwrap_or_else(|| format!("{}-e{}", unit.unit_id, unit.epoch));

        // Pre-spawn checkpoint so mid-turn `qioqiod` crash recovery finds exact lineage paths.
        let unit = self.store.checkpoint_unit(
            &unit.unit_id,
            Some(&resolved_session_id),
            session_dir.to_str(),
            resolved_events_log.to_str(),
            unit.head_event_id.as_deref(),
            resolved_radix_state.to_str(),
        )?;

        let mode = if let Some(events_path) = existing_events_log {
            UnitLaunchMode::ResumeContinue {
                session_dir: session_dir.clone(),
                events_log_path: events_path,
                head_event_id: unit.head_event_id.clone(),
            }
        } else if unit.epoch > 1 {
            UnitLaunchMode::CleanEpoch {
                epoch: unit.epoch,
                session_dir: session_dir.clone(),
                radix_state_path: Some(resolved_radix_state),
                compact_asset_index: None,
                archived_handoffs: Vec::new(),
                seed_prompt: effective_prompt.clone(),
            }
        } else {
            UnitLaunchMode::Fresh {
                session_dir: session_dir.clone(),
            }
        };

        let (pause_tx, pause_rx) = watch::channel(PauseStateSignal::default());
        let done_notify = Arc::new(Notify::new());
        let untrusted_repo =
            self.config.untrusted_repo || mission.provenance.eq_ignore_ascii_case("untrusted");
        let ctx = UnitLaunchContext {
            mission: mission.clone(),
            unit: unit.clone(),
            mode,
            effective_prompt,
            pending_steer,
            untrusted_repo,
        };

        let scheduler = Arc::clone(self);
        let executor = Arc::clone(&self.executor);
        let unit_id = unit.unit_id.clone();
        let mission_id = mission.mission_id.clone();
        let epoch = unit.epoch;
        let done_signal = Arc::clone(&done_notify);

        {
            // Spawn inside the synchronous `active_units` lock so a fast-finishing unit cannot
            // call `finish_unit_execution -> active_units.remove` before `insert` completes.
            let mut active = self
                .active_units
                .lock()
                .map_err(|_| DaemonError::Backend("active_units mutex poisoned".to_owned()))?;
            let join = tokio::spawn(async move {
                let res = executor.run_unit(ctx, pause_rx).await;
                scheduler.finish_unit_execution(&mission_id, &unit_id, res).await;
                done_signal.notify_waiters();
            });
            active.insert(
                unit.unit_id.clone(),
                ActiveUnitHandle {
                    pause_tx,
                    done_notify,
                    join,
                },
            );
        }

        let snap = self.publish_snapshot(Some(&mission.mission_id)).await;
        self.emit_notification(
            MissionNotification::UnitStarted {
                mission_id: mission.mission_id,
                unit_id: unit.unit_id,
                epoch,
            },
            snap,
            false,
        );
        Ok(())
    }

    async fn finish_unit_execution(
        self: &Arc<Self>,
        mission_id: &str,
        unit_id: &str,
        result: DaemonResult<UnitRunOutcome>,
    ) {
        if let Ok(mut guard) = self.active_units.lock() {
            guard.remove(unit_id);
        }

        match result {
            Ok(outcome) => {
                let _ = self.store.checkpoint_unit(
                    unit_id,
                    outcome.session_id.as_deref(),
                    outcome.session_dir.as_deref().and_then(|p| p.to_str()),
                    outcome.events_log_path.as_deref().and_then(|p| p.to_str()),
                    outcome.head_event_id.as_deref(),
                    outcome.radix_state_path.as_deref().and_then(|p| p.to_str()),
                );
                if outcome.verified_findings > 0 || outcome.candidate_findings > 0 {
                    let _ = self.store.record_findings(
                        unit_id,
                        outcome.verified_findings,
                        outcome.candidate_findings,
                    );
                }

                let is_clean_epoch_yield = matches!(
                    outcome.termination,
                    UnitTerminationReason::YieldSuggested { .. }
                        | UnitTerminationReason::CompactionFatigue { .. }
                );

                // Apply non-CleanEpoch unit termination status BEFORE budget debit/mission pause
                // so a finished unit (`Succeeded`, `Suspended`, `Failed`, `Cancelled`, `BudgetExhausted`)
                // is never overwritten to `Paused` and re-launched on `extend_budget`.
                if !is_clean_epoch_yield {
                    match &outcome.termination {
                        UnitTerminationReason::Completed => {
                            let _ = self.store.transition_unit(
                                unit_id,
                                UnitStatus::Succeeded,
                                false,
                                "completed",
                                json!({ "status": "succeeded" }),
                            );
                        }
                        UnitTerminationReason::PausedReleaseLock => {
                            let _ = self.store.transition_unit(
                                unit_id,
                                UnitStatus::Suspended,
                                true,
                                "paused",
                                json!({ "release_lock": true }),
                            );
                        }
                        UnitTerminationReason::UnitBudgetExhausted => {
                            let _ = self.store.transition_unit(
                                unit_id,
                                UnitStatus::BudgetExhausted,
                                true,
                                "budget_exceeded",
                                json!({ "tier": "unit" }),
                            );
                        }
                        UnitTerminationReason::Cancelled => {
                            let already_exhausted = self
                                .store
                                .get_unit(unit_id)
                                .ok()
                                .flatten()
                                .is_some_and(|u| u.status == UnitStatus::BudgetExhausted);
                            if !already_exhausted {
                                let _ = self.store.transition_unit(
                                    unit_id,
                                    UnitStatus::Cancelled,
                                    true,
                                    "failed",
                                    json!({ "cancelled": true }),
                                );
                            }
                        }
                        UnitTerminationReason::Failed(err) => {
                            let _ = self.store.transition_unit(
                                unit_id,
                                UnitStatus::Failed,
                                true,
                                "failed",
                                json!({ "error": err }),
                            );
                        }
                        UnitTerminationReason::YieldSuggested { .. }
                        | UnitTerminationReason::CompactionFatigue { .. } => {}
                    }
                }

                let debit = if outcome.tokens_used > 0 || outcome.active_wall_secs > 0 {
                    self.store
                        .debit_budget(unit_id, outcome.tokens_used, outcome.active_wall_secs)
                        .ok()
                } else {
                    None
                };

                if is_clean_epoch_yield {
                    self.handle_clean_epoch_yield(mission_id, unit_id, &outcome)
                        .await;
                    if let Some(ref d) = debit
                        && d.mission_exceeded
                    {
                        let _ = self.handle_mission_budget_exceeded(mission_id, d).await;
                    }
                    return;
                }

                let mission_exceeded = debit.as_ref().is_some_and(|d| d.mission_exceeded);

                if !mission_exceeded {
                    if matches!(
                        outcome.termination,
                        UnitTerminationReason::Completed
                            | UnitTerminationReason::PausedReleaseLock
                            | UnitTerminationReason::UnitBudgetExhausted
                            | UnitTerminationReason::Cancelled
                            | UnitTerminationReason::Failed(_)
                    ) {
                        if outcome.termination != UnitTerminationReason::PausedReleaseLock {
                            let _ = self.store.reconcile_mission_completion(mission_id);
                        }
                        let _ = self.tick_mission_boxed(mission_id).await;
                    } else {
                        let _ = self.store.reconcile_mission_completion(mission_id);
                    }
                }

                let snap = self.publish_snapshot(Some(mission_id)).await;
                match outcome.termination {
                    UnitTerminationReason::Completed => {
                        let trigger_advisor = outcome.verified_findings > 0;
                        self.emit_notification(
                            MissionNotification::UnitCompleted {
                                mission_id: mission_id.to_owned(),
                                unit_id: unit_id.to_owned(),
                                status: UnitStatus::Succeeded,
                            },
                            snap,
                            trigger_advisor,
                        );
                    }
                    UnitTerminationReason::PausedReleaseLock => {
                        self.emit_notification(
                            MissionNotification::UnitSuspended {
                                mission_id: mission_id.to_owned(),
                                unit_id: unit_id.to_owned(),
                            },
                            snap,
                            false,
                        );
                    }
                    UnitTerminationReason::UnitBudgetExhausted => {
                        self.emit_notification(
                            MissionNotification::UnitBudgetExhausted {
                                mission_id: mission_id.to_owned(),
                                unit_id: unit_id.to_owned(),
                            },
                            snap,
                            true,
                        );
                    }
                    UnitTerminationReason::Cancelled => {
                        let final_status = self
                            .store
                            .get_unit(unit_id)
                            .ok()
                            .flatten()
                            .map(|u| u.status)
                            .unwrap_or(UnitStatus::Cancelled);
                        self.emit_notification(
                            MissionNotification::UnitCompleted {
                                mission_id: mission_id.to_owned(),
                                unit_id: unit_id.to_owned(),
                                status: final_status,
                            },
                            snap,
                            false,
                        );
                    }
                    UnitTerminationReason::Failed(_) => {
                        self.emit_notification(
                            MissionNotification::UnitCompleted {
                                mission_id: mission_id.to_owned(),
                                unit_id: unit_id.to_owned(),
                                status: UnitStatus::Failed,
                            },
                            snap,
                            true,
                        );
                    }
                    UnitTerminationReason::YieldSuggested { .. }
                    | UnitTerminationReason::CompactionFatigue { .. } => {}
                }

                if let Some(ref d) = debit {
                    if d.mission_exceeded {
                        let _ = self.handle_mission_budget_exceeded(mission_id, d).await;
                    } else if d.unit_exceeded && !matches!(outcome.termination, UnitTerminationReason::UnitBudgetExhausted) {
                        self.emit_notification(
                            MissionNotification::UnitBudgetExhausted {
                                mission_id: mission_id.to_owned(),
                                unit_id: unit_id.to_owned(),
                            },
                            self.publish_snapshot(Some(mission_id)).await,
                            true,
                        );
                    }
                }
            }
            Err(err) => {
                let _ = self.store.transition_unit(
                    unit_id,
                    UnitStatus::Failed,
                    true,
                    "failed",
                    json!({ "error": err.to_string() }),
                );
                let _ = self.store.reconcile_mission_completion(mission_id);
                let _ = self.tick_mission_boxed(mission_id).await;
                let snap = self.publish_snapshot(Some(mission_id)).await;
                self.emit_notification(
                    MissionNotification::UnitCompleted {
                        mission_id: mission_id.to_owned(),
                        unit_id: unit_id.to_owned(),
                        status: UnitStatus::Failed,
                    },
                    snap,
                    true,
                );
            }
        }
    }

    async fn handle_clean_epoch_yield(
        self: &Arc<Self>,
        mission_id: &str,
        unit_id: &str,
        outcome: &UnitRunOutcome,
    ) {
        let Ok(Some(unit)) = self.store.get_unit(unit_id) else {
            return;
        };
        let Ok(Some(mission)) = self.store.get_mission(mission_id) else {
            return;
        };
        let next_epoch = unit.epoch.saturating_add(1);
        let new_session_dir = self
            .store
            .sessions_root_dir()
            .join(mission_id)
            .join(unit_id)
            .join(format!("epoch-{next_epoch}"));
        let prior_dir_owned = outcome
            .session_dir
            .clone()
            .or_else(|| unit.session_dir.as_deref().map(PathBuf::from));

        let untrusted_repo =
            self.config.untrusted_repo || mission.provenance.eq_ignore_ascii_case("untrusted");
        match prepare_clean_epoch_handoff_for_slots(
            &unit,
            prior_dir_owned.as_deref(),
            std::path::Path::new(&mission.workdir),
            untrusted_repo,
            mission.max_slots,
            &new_session_dir,
            outcome.compact_asset_index.as_deref(),
        ) {
            Ok(artifacts) => {
                let new_sid = format!("{unit_id}-e{}", artifacts.new_epoch);
                let _ = self.store.advance_clean_epoch(
                    unit_id,
                    &artifacts.seed_prompt,
                    &new_sid,
                    &artifacts.new_session_dir.to_string_lossy(),
                    &artifacts.new_events_log_path.to_string_lossy(),
                    artifacts
                        .carried_radix_state_path
                        .as_deref()
                        .and_then(|p| p.to_str()),
                );
                let _ = self.tick_mission_boxed(mission_id).await;
                let snap = self.publish_snapshot(Some(mission_id)).await;
                self.emit_notification(
                    MissionNotification::UnitCleanEpoch {
                        mission_id: mission_id.to_owned(),
                        unit_id: unit_id.to_owned(),
                        new_epoch: artifacts.new_epoch,
                    },
                    snap,
                    true,
                );
            }
            Err(err) => {
                let _ = self.store.transition_unit(
                    unit_id,
                    UnitStatus::Failed,
                    true,
                    "failed",
                    json!({ "error": format!("clean epoch handoff failed: {err}") }),
                );
                let _ = self.store.reconcile_mission_completion(mission_id);
                let _ = self.publish_snapshot(Some(mission_id)).await;
            }
        }
    }

    /// Reports incremental unit token/active-wall usage and findings (enforcing Tier 1 & Tier 2).
    pub async fn report_unit_progress(
        self: &Arc<Self>,
        unit_id: &str,
        delta_tokens: u64,
        delta_active_wall_secs: u64,
        verified_delta: usize,
        candidate_delta: usize,
    ) -> DaemonResult<BudgetDebitOutcome> {
        let unit = self
            .store
            .get_unit(unit_id)?
            .ok_or_else(|| DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found")))?;
        if verified_delta > 0 || candidate_delta > 0 {
            let updated = self
                .store
                .record_findings(unit_id, verified_delta, candidate_delta)?;
            let snap = self.publish_snapshot(Some(&unit.mission_id)).await;
            self.emit_notification(
                MissionNotification::UnitFindingReported {
                    mission_id: unit.mission_id.clone(),
                    unit_id: unit_id.to_owned(),
                    verified_findings: updated.verified_findings,
                    candidate_findings: updated.candidate_findings,
                },
                snap,
                verified_delta > 0,
            );
        }

        let debit = self
            .store
            .debit_budget(unit_id, delta_tokens, delta_active_wall_secs)?;
        if debit.mission_exceeded {
            self.handle_mission_budget_exceeded(&unit.mission_id, &debit)
                .await?;
        } else if debit.unit_exceeded {
            self.signal_unit_pause(unit_id, true, true, Some("unit_budget_exhausted"))?;
            let snap = self.publish_snapshot(Some(&unit.mission_id)).await;
            self.emit_notification(
                MissionNotification::UnitBudgetExhausted {
                    mission_id: unit.mission_id,
                    unit_id: unit_id.to_owned(),
                },
                snap,
                true,
            );
        } else {
            let _ = self.publish_snapshot(Some(&unit.mission_id)).await;
        }
        Ok(debit)
    }

    async fn handle_mission_budget_exceeded(
        self: &Arc<Self>,
        mission_id: &str,
        debit: &BudgetDebitOutcome,
    ) -> DaemonResult<()> {
        let units = self.store.list_units(mission_id)?;
        for unit in units {
            if unit.status == UnitStatus::Running {
                let _ = self.signal_unit_pause(&unit.unit_id, false, false, Some("mission_budget_paused"));
                let _ = self.executor.notify_pause(&unit, false).await;
                let _ = self.store.transition_unit(
                    &unit.unit_id,
                    UnitStatus::Paused,
                    false,
                    "paused",
                    json!({ "reason": "mission_budget_paused", "release_lock": false }),
                );
            }
        }
        let mission = self.store.get_mission(mission_id)?;
        let (tok_cap, wall_cap) = mission
            .as_ref()
            .map(|m| (m.mission_token_budget, m.mission_wall_budget_secs))
            .unwrap_or((0, 0));

        let snap = self.publish_snapshot(Some(mission_id)).await;
        if let Some(mgr) = &self.multi_session {
            mgr.broadcast_alert_all(
                "mission_budget_paused",
                format!(
                    "Mission '{mission_id}' paused on Tier 2 budget ({}/{} tokens, {}/{}s wall); call extend_budget to resume",
                    debit.mission_tokens_used, tok_cap, debit.mission_wall_secs_used, wall_cap
                ),
                vec!["extend_budget".to_owned(), "cancel".to_owned()],
            )
            .await;
        }
        self.fire_webhook(
            mission_id,
            "mission_budget_paused",
            SessionStatus::Paused,
            format!(
                "Mission paused on Tier 2 budget ({}/{} tokens, {}/{}s wall)",
                debit.mission_tokens_used, tok_cap, debit.mission_wall_secs_used, wall_cap
            ),
        );
        self.emit_notification(
            MissionNotification::MissionBudgetPaused {
                mission_id: mission_id.to_owned(),
                tokens_used: debit.mission_tokens_used,
                mission_token_budget: tok_cap,
                wall_secs_used: debit.mission_wall_secs_used,
                mission_wall_budget_secs: wall_cap,
            },
            snap,
            true,
        );
        Ok(())
    }

    fn signal_unit_pause(
        &self,
        unit_id: &str,
        release_lock: bool,
        cancelled: bool,
        reason: Option<&str>,
    ) -> DaemonResult<Option<Arc<Notify>>> {
        let guard = self
            .active_units
            .lock()
            .map_err(|_| DaemonError::Backend("active_units mutex poisoned".to_owned()))?;
        let Some(handle) = guard.get(unit_id) else {
            return Ok(None);
        };
        let _ = handle.pause_tx.send(PauseStateSignal {
            paused: true,
            release_lock,
            cancelled,
            reason: reason.map(str::to_owned),
            updated_at_ms: Some(now_ms()),
        });
        Ok(Some(Arc::clone(&handle.done_notify)))
    }

    fn signal_unit_resume(&self, unit_id: &str) -> DaemonResult<bool> {
        let guard = self
            .active_units
            .lock()
            .map_err(|_| DaemonError::Backend("active_units mutex poisoned".to_owned()))?;
        let Some(handle) = guard.get(unit_id) else {
            return Ok(false);
        };
        let _ = handle.pause_tx.send(PauseStateSignal {
            paused: false,
            release_lock: false,
            cancelled: false,
            reason: None,
            updated_at_ms: Some(now_ms()),
        });
        Ok(true)
    }

    /// Hot-pauses (`release_lock = false`) or cold-suspends (`release_lock = true`) a unit.
    pub async fn pause_unit(
        self: &Arc<Self>,
        mission_id: &str,
        unit_id: &str,
        release_lock: bool,
    ) -> DaemonResult<MissionSummarySnapshot> {
        let unit = self
            .store
            .get_unit(unit_id)?
            .ok_or_else(|| DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found")))?;
        if unit.mission_id != mission_id {
            return Err(DaemonError::InvalidTarget(format!(
                "unit '{unit_id}' does not belong to mission '{mission_id}'"
            )));
        }

        let maybe_done = self.signal_unit_pause(unit_id, release_lock, false, Some("operator_pause"))?;
        self.executor.notify_pause(&unit, release_lock).await?;

        if release_lock {
            let mut timed_out = false;
            if let Some(done) = maybe_done {
                let wait = self
                    .config
                    .release_lock_wait_timeout
                    .unwrap_or_else(|| Duration::from_secs(15));
                if tokio::time::timeout(wait, done.notified()).await.is_err() {
                    timed_out = true;
                }
            }
            if timed_out {
                // Never release `resource_lock` while the first process is still alive: force-stop
                // it before transitioning to `Suspended`.
                let _ = self.executor.cancel_running_unit(&unit).await;
            }
            if let Some(latest) = self.store.get_unit(unit_id)?
                && matches!(latest.status, UnitStatus::Running | UnitStatus::Paused)
            {
                self.store.transition_unit(
                    unit_id,
                    UnitStatus::Suspended,
                    true,
                    "paused",
                    json!({ "release_lock": true, "timed_out": timed_out }),
                )?;
                let _ = self.tick_mission(mission_id).await?;
            }
        } else {
            self.store.transition_unit(
                unit_id,
                UnitStatus::Paused,
                false,
                "paused",
                json!({ "release_lock": false }),
            )?;
        }

        let snap = self
            .publish_snapshot(Some(mission_id))
            .await
            .ok_or_else(|| DaemonError::Backend("missing mission snapshot".to_owned()))?;
        self.emit_notification(
            MissionNotification::UnitPaused {
                mission_id: mission_id.to_owned(),
                unit_id: unit_id.to_owned(),
                release_lock,
            },
            Some(snap.clone()),
            false,
        );
        Ok(snap)
    }

    /// Resumes a hot-`Paused` or cold-`Suspended` unit.
    pub async fn resume_unit(
        self: &Arc<Self>,
        mission_id: &str,
        unit_id: &str,
    ) -> DaemonResult<MissionSummarySnapshot> {
        let unit = self
            .store
            .get_unit(unit_id)?
            .ok_or_else(|| DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found")))?;
        if unit.mission_id != mission_id {
            return Err(DaemonError::InvalidTarget(format!(
                "unit '{unit_id}' does not belong to mission '{mission_id}'"
            )));
        }

        if unit.status == UnitStatus::Paused && !unit.release_lock_on_pause {
            let live = self.signal_unit_resume(unit_id)?;
            if live {
                self.executor.notify_resume(&unit).await?;
                self.store.transition_unit(
                    unit_id,
                    UnitStatus::Running,
                    false,
                    "resumed",
                    json!({ "mode": "hot" }),
                )?;
            } else {
                // Live process no longer exists; re-queue as `Queued` (`release_lock_on_pause = false`)
                // so `claim_next_ready_unit` can dispatch it immediately with exact lineage.
                self.store.transition_unit(
                    unit_id,
                    UnitStatus::Queued,
                    false,
                    "resumed",
                    json!({ "mode": "cold_fallback" }),
                )?;
                let _ = self.tick_mission(mission_id).await?;
            }
        } else {
            if let Some(mission) = self.store.get_mission(mission_id)?
                && mission.status == MissionStatus::Paused
            {
                self.store.transition_mission(
                    mission_id,
                    MissionStatus::Running,
                    "resumed",
                    json!({ "unit_id": unit_id }),
                )?;
            }
            if matches!(
                unit.status,
                UnitStatus::Suspended | UnitStatus::BudgetExhausted
            ) || unit.release_lock_on_pause
            {
                self.store.prepare_unit_for_resume(unit_id)?;
            }
            // Dispatches immediately if max_slots and resource_lock allow; otherwise remains
            // `Queued` (with preserved events_log_path for ResumeContinue) until a slot opens.
            let _ = self.tick_mission(mission_id).await?;
        }

        let snap = self
            .publish_snapshot(Some(mission_id))
            .await
            .ok_or_else(|| DaemonError::Backend("missing mission snapshot".to_owned()))?;
        self.emit_notification(
            MissionNotification::UnitResumed {
                mission_id: mission_id.to_owned(),
                unit_id: unit_id.to_owned(),
            },
            Some(snap.clone()),
            false,
        );
        Ok(snap)
    }

    /// Steers a live unit immediately or buffers `pending_steer` for `Queued | Suspended` units.
    pub async fn steer_unit(
        self: &Arc<Self>,
        mission_id: &str,
        unit_id: Option<&str>,
        message: String,
    ) -> DaemonResult<MissionSummarySnapshot> {
        let target_unit_id = match unit_id {
            Some(uid) => {
                let unit = self
                    .store
                    .get_unit(uid)?
                    .ok_or_else(|| DaemonError::InvalidTarget(format!("unit '{uid}' not found")))?;
                if unit.mission_id != mission_id {
                    return Err(DaemonError::InvalidTarget(format!(
                        "unit '{uid}' does not belong to mission '{mission_id}'"
                    )));
                }
                uid.to_owned()
            }
            None => {
                let units = self.store.list_units(mission_id)?;
                units
                    .into_iter()
                    .find(|u| matches!(u.status, UnitStatus::Running | UnitStatus::Paused | UnitStatus::Suspended | UnitStatus::Queued))
                    .map(|u| u.unit_id)
                    .ok_or_else(|| {
                        DaemonError::InvalidTarget(format!(
                            "no steerable unit found in mission '{mission_id}'"
                        ))
                    })?
            }
        };

        let (unit, forwarded_hot) = self.store.steer_unit(&target_unit_id, &message)?;
        if forwarded_hot {
            self.executor.steer_running_unit(&unit, &message).await?;
        }
        let snap = self
            .publish_snapshot(Some(mission_id))
            .await
            .ok_or_else(|| DaemonError::Backend("missing mission snapshot".to_owned()))?;
        self.emit_notification(
            MissionNotification::UnitSteered {
                mission_id: mission_id.to_owned(),
                unit_id: target_unit_id,
                forwarded_hot,
            },
            Some(snap.clone()),
            false,
        );
        Ok(snap)
    }

    /// Extends Tier 2 Mission budget (or optional Tier 1 Unit budget) and resumes paused/queued work.
    pub async fn extend_budget(
        self: &Arc<Self>,
        mission_id: &str,
        additional_tokens: u64,
        additional_wall_secs: u64,
    ) -> DaemonResult<MissionSummarySnapshot> {
        self.extend_budget_for_target(mission_id, None, additional_tokens, additional_wall_secs)
            .await
    }

    pub async fn extend_budget_for_target(
        self: &Arc<Self>,
        mission_id: &str,
        unit_id: Option<&str>,
        additional_tokens: u64,
        additional_wall_secs: u64,
    ) -> DaemonResult<MissionSummarySnapshot> {
        if let Some(uid) = unit_id {
            let unit = self
                .store
                .get_unit(uid)?
                .ok_or_else(|| DaemonError::InvalidTarget(format!("unit '{uid}' not found")))?;
            if unit.mission_id != mission_id {
                return Err(DaemonError::InvalidTarget(format!(
                    "unit '{uid}' does not belong to mission '{mission_id}'"
                )));
            }
            let _ = self
                .store
                .extend_unit_budget(uid, additional_tokens, additional_wall_secs)?;
        }
        let mission = self
            .store
            .extend_budget(mission_id, additional_tokens, additional_wall_secs, true)?;
        let units = self.store.list_units(mission_id)?;
        for unit in units {
            if unit.status == UnitStatus::Paused && !unit.release_lock_on_pause {
                let _ = self.resume_unit(mission_id, &unit.unit_id).await?;
            } else if unit_id.is_none() && unit.status == UnitStatus::BudgetExhausted {
                let _ = self.store.prepare_unit_for_resume(&unit.unit_id)?;
            }
        }
        let _ = self.tick_mission(mission_id).await?;
        let snap = self
            .publish_snapshot(Some(mission_id))
            .await
            .ok_or_else(|| DaemonError::Backend("missing mission snapshot".to_owned()))?;
        self.emit_notification(
            MissionNotification::MissionBudgetExtended {
                mission_id: mission_id.to_owned(),
                mission_token_budget: mission.mission_token_budget,
                mission_wall_budget_secs: mission.mission_wall_budget_secs,
            },
            Some(snap.clone()),
            false,
        );
        Ok(snap)
    }

    /// Cancels a unit or the entire Mission.
    pub async fn cancel(
        self: &Arc<Self>,
        mission_id: &str,
        unit_id: Option<&str>,
    ) -> DaemonResult<MissionSummarySnapshot> {
        if let Some(uid) = unit_id {
            let unit = self
                .store
                .get_unit(uid)?
                .ok_or_else(|| DaemonError::InvalidTarget(format!("unit '{uid}' not found")))?;
            if unit.mission_id != mission_id {
                return Err(DaemonError::InvalidTarget(format!(
                    "unit '{uid}' does not belong to mission '{mission_id}'"
                )));
            }
            let _ = self.signal_unit_pause(uid, true, true, Some("cancelled"));
            let _ = self.executor.cancel_running_unit(&unit).await;
            self.store.transition_unit(
                uid,
                UnitStatus::Cancelled,
                true,
                "failed",
                json!({ "cancelled": true }),
            )?;
            let _ = self.store.reconcile_mission_completion(mission_id);
            if self
                .store
                .get_mission(mission_id)?
                .is_some_and(|m| m.status == MissionStatus::Running)
            {
                let _ = self.tick_mission(mission_id).await;
            }
        } else {
            let units = self.store.list_units(mission_id)?;
            for unit in units {
                if matches!(
                    unit.status,
                    UnitStatus::Queued | UnitStatus::Running | UnitStatus::Paused | UnitStatus::Suspended
                ) {
                    let _ = self.signal_unit_pause(&unit.unit_id, true, true, Some("mission_cancelled"));
                    let _ = self.executor.cancel_running_unit(&unit).await;
                    let _ = self.store.transition_unit(
                        &unit.unit_id,
                        UnitStatus::Cancelled,
                        true,
                        "failed",
                        json!({ "cancelled": true }),
                    );
                }
            }
            self.store.transition_mission(
                mission_id,
                MissionStatus::Cancelled,
                "failed",
                json!({ "cancelled": true }),
            )?;
        }

        let snap = self
            .publish_snapshot(Some(mission_id))
            .await
            .ok_or_else(|| DaemonError::Backend("missing mission snapshot".to_owned()))?;
        Ok(snap)
    }

    /// Shuts down active unit background tasks cleanly when `qioqiod` exits.
    pub async fn shutdown(&self) {
        let handles: Vec<ActiveUnitHandle> = {
            let mut guard = match self.active_units.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.drain().map(|(_, h)| h).collect()
        };
        let mut joins = Vec::with_capacity(handles.len());
        for handle in handles {
            let _ = handle.pause_tx.send(PauseStateSignal {
                paused: true,
                release_lock: true,
                cancelled: false,
                reason: Some("daemon_shutdown".to_owned()),
                updated_at_ms: Some(now_ms()),
            });
            joins.push(handle.join);
        }
        // Wait concurrently with a grace window longer than executor's 8s cold-suspend timeout.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(9);
        for mut join in joins {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, &mut join).await.is_err() {
                join.abort();
                let _ = join.await;
            }
        }
    }
}

#[async_trait]
impl MissionControlHandler for MissionScheduler {
    async fn handle_mission_control(
        &self,
        _req: MissionControlRequest,
    ) -> DaemonResult<MissionSummarySnapshot> {
        Err(DaemonError::Unsupported(
            "MissionControlHandler requires Arc<MissionScheduler> wrapper".to_owned(),
        ))
    }

    async fn current_snapshot(
        &self,
        mission_id: Option<&str>,
    ) -> DaemonResult<Option<MissionSummarySnapshot>> {
        self.store.snapshot(mission_id, self.current_cloud_tasks())
    }
}

/// Wrapper implementing [`MissionControlHandler`] for `Arc<MissionScheduler>`.
#[derive(Clone, Debug)]
pub struct SchedulerControlAdapter {
    scheduler: Arc<MissionScheduler>,
}

impl SchedulerControlAdapter {
    #[must_use]
    pub fn new(scheduler: Arc<MissionScheduler>) -> Self {
        Self { scheduler }
    }
}

#[async_trait]
impl MissionControlHandler for SchedulerControlAdapter {
    async fn handle_mission_control(
        &self,
        req: MissionControlRequest,
    ) -> DaemonResult<MissionSummarySnapshot> {
        let action = MissionControlAction::parse(&req.action).ok_or_else(|| {
            DaemonError::InvalidTarget(format!("unknown mission control action '{}'", req.action))
        })?;
        match action {
            MissionControlAction::Pause => {
                if let Some(uid) = req.unit_id.as_deref() {
                    self.scheduler
                        .pause_unit(&req.mission_id, uid, req.release_lock)
                        .await
                } else {
                    // Transition mission to Paused BEFORE pausing running units so `tick_mission`
                    // never claims queued units mid-pause when `release_lock = true`.
                    self.scheduler
                        .store()
                        .transition_mission(
                            &req.mission_id,
                            MissionStatus::Paused,
                            "paused",
                            json!({ "release_lock": req.release_lock }),
                        )?;
                    let units = self.scheduler.store().list_units(&req.mission_id)?;
                    for unit in units {
                        let should_pause = unit.status == UnitStatus::Running
                            || (req.release_lock
                                && unit.status == UnitStatus::Paused
                                && !unit.release_lock_on_pause);
                        if should_pause {
                            let _ = self
                                .scheduler
                                .pause_unit(&req.mission_id, &unit.unit_id, req.release_lock)
                                .await?;
                        }
                    }
                    self.scheduler
                        .publish_snapshot(Some(&req.mission_id))
                        .await
                        .ok_or_else(|| DaemonError::Backend("missing mission snapshot".to_owned()))
                }
            }
            MissionControlAction::Resume => {
                let add_tok = req.additional_tokens.unwrap_or(0);
                let add_wall = req.additional_wall_secs.unwrap_or(0);
                if add_tok > 0 || add_wall > 0 {
                    return self
                        .scheduler
                        .extend_budget_for_target(
                            &req.mission_id,
                            req.unit_id.as_deref(),
                            add_tok,
                            add_wall,
                        )
                        .await;
                }
                if let Some(uid) = req.unit_id.as_deref() {
                    self.scheduler.resume_unit(&req.mission_id, uid).await
                } else {
                    self.scheduler.store().transition_mission(
                        &req.mission_id,
                        MissionStatus::Running,
                        "resumed",
                        json!({}),
                    )?;
                    let units = self.scheduler.store().list_units(&req.mission_id)?;
                    for unit in units {
                        if matches!(
                            unit.status,
                            UnitStatus::Paused | UnitStatus::Suspended | UnitStatus::BudgetExhausted
                        ) {
                            let _ = self
                                .scheduler
                                .resume_unit(&req.mission_id, &unit.unit_id)
                                .await?;
                        }
                    }
                    let _ = self.scheduler.tick_mission(&req.mission_id).await?;
                    self.scheduler
                        .publish_snapshot(Some(&req.mission_id))
                        .await
                        .ok_or_else(|| DaemonError::Backend("missing mission snapshot".to_owned()))
                }
            }
            MissionControlAction::Steer => {
                let msg = req.message.ok_or_else(|| {
                    DaemonError::InvalidTarget("steer action requires message".to_owned())
                })?;
                self.scheduler
                    .steer_unit(&req.mission_id, req.unit_id.as_deref(), msg)
                    .await
            }
            MissionControlAction::ExtendBudget => {
                self.scheduler
                    .extend_budget_for_target(
                        &req.mission_id,
                        req.unit_id.as_deref(),
                        req.additional_tokens.unwrap_or(0),
                        req.additional_wall_secs.unwrap_or(0),
                    )
                    .await
            }
            MissionControlAction::Cancel => {
                self.scheduler
                    .cancel(&req.mission_id, req.unit_id.as_deref())
                    .await
            }
            MissionControlAction::Tick => {
                if let Some(mission) = self.scheduler.store().get_mission(&req.mission_id)?
                    && matches!(mission.status, MissionStatus::Pending | MissionStatus::Running)
                {
                    let _ = self.scheduler.tick_mission(&req.mission_id).await?;
                }
                self.scheduler
                    .publish_snapshot(Some(&req.mission_id))
                    .await
                    .ok_or_else(|| DaemonError::Backend("missing mission snapshot".to_owned()))
            }
        }
    }

    async fn current_snapshot(
        &self,
        mission_id: Option<&str>,
    ) -> DaemonResult<Option<MissionSummarySnapshot>> {
        self.scheduler
            .store()
            .snapshot(mission_id, self.scheduler.current_cloud_tasks())
    }
}
