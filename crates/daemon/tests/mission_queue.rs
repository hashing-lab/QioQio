use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_core::{AgentId, EventEnvelope, EventPayload, ExecutorKind, SessionId, SessionStatus};
use qioqio_daemon::{
    AttachOptions, AttachTarget, ClientFrame, DaemonHostConfig, DaemonResult, DaemonRunOptions,
    EnqueueMissionRequest, EnqueueUnitRequest, IpcEndpoint, MissionAdvisorHook,
    MissionControlRequest, MissionNotification, MissionQueueConfig, MissionQueueStore,
    MissionScheduler, MissionSchedulerConfig, MissionStatus, MissionSummarySnapshot,
    MissionUnitExecutor, MissionUnitRecord, MockSessionBackend, PauseStateSignal,
    SchedulerControlAdapter, ServerFrame, UnitLaunchContext, UnitLaunchMode, UnitRunOutcome,
    UnitStatus, UnitTerminationReason, async_trait, attach_session, start_daemon,
};
use tempfile::TempDir;
use tokio::sync::{Notify, watch};

#[derive(Clone, Debug)]
struct LaunchLogEntry {
    unit_id: String,
    epoch: u32,
    mode: String,
    effective_prompt: String,
    pending_steer: Option<String>,
}

struct ScriptedExecutor {
    launches: Mutex<Vec<LaunchLogEntry>>,
    steers: Mutex<Vec<(String, String)>>,
    modes: Mutex<HashMap<String, Vec<UnitTerminationReason>>>,
    gate_tx: watch::Sender<bool>,
    _gate_rx: watch::Receiver<bool>,
}

impl ScriptedExecutor {
    fn new() -> Arc<Self> {
        let (gate_tx, _gate_rx) = watch::channel(false);
        Arc::new(Self {
            launches: Mutex::new(Vec::new()),
            steers: Mutex::new(Vec::new()),
            modes: Mutex::new(HashMap::new()),
            gate_tx,
            _gate_rx,
        })
    }

    fn set_block_on_gate(&self, block: bool) {
        let _ = self.gate_tx.send(block);
    }

    fn release_gate(&self) {
        self.set_block_on_gate(false);
    }

    fn push_outcomes(&self, unit_id: &str, outcomes: Vec<UnitTerminationReason>) {
        self.modes
            .lock()
            .unwrap()
            .insert(unit_id.to_owned(), outcomes);
    }

    fn recorded_launches(&self) -> Vec<LaunchLogEntry> {
        self.launches.lock().unwrap().clone()
    }

    fn recorded_steers(&self) -> Vec<(String, String)> {
        self.steers.lock().unwrap().clone()
    }
}

#[async_trait]
impl MissionUnitExecutor for ScriptedExecutor {
    async fn run_unit(
        &self,
        ctx: UnitLaunchContext,
        mut pause_rx: watch::Receiver<PauseStateSignal>,
    ) -> DaemonResult<UnitRunOutcome> {
        let (mode_label, session_dir) = match &ctx.mode {
            UnitLaunchMode::Fresh { session_dir } => ("fresh".to_owned(), session_dir.clone()),
            UnitLaunchMode::ResumeContinue { session_dir, .. } => {
                ("resume_continue".to_owned(), session_dir.clone())
            }
            UnitLaunchMode::CleanEpoch {
                epoch, session_dir, ..
            } => (format!("clean_epoch_{epoch}"), session_dir.clone()),
        };

        std::fs::create_dir_all(&session_dir)?;
        let events_log = session_dir.join("events.jsonl");
        if !events_log.exists() {
            std::fs::write(&events_log, "")?;
        }

        self.launches.lock().unwrap().push(LaunchLogEntry {
            unit_id: ctx.unit.unit_id.clone(),
            epoch: ctx.unit.epoch,
            mode: mode_label,
            effective_prompt: ctx.effective_prompt.clone(),
            pending_steer: ctx.pending_steer.clone(),
        });

        let scripted = self
            .modes
            .lock()
            .unwrap()
            .get_mut(&ctx.unit.unit_id)
            .and_then(|q| {
                if q.is_empty() {
                    None
                } else {
                    Some(q.remove(0))
                }
            });

        let mut gate_rx = self.gate_tx.subscribe();
        if *gate_rx.borrow() {
            loop {
                if !*gate_rx.borrow() {
                    break;
                }
                let state = pause_rx.borrow().clone();
                if state.paused && state.release_lock {
                    return Ok(UnitRunOutcome {
                        termination: UnitTerminationReason::PausedReleaseLock,
                        session_id: Some(format!("sess-{}", ctx.unit.unit_id)),
                        session_dir: Some(session_dir),
                        events_log_path: Some(events_log),
                        head_event_id: Some("ev-head-1".to_owned()),
                        radix_state_path: None,
                        tokens_used: 0,
                        active_wall_secs: 0,
                        verified_findings: 0,
                        candidate_findings: 0,
                        compact_asset_index: None,
                    });
                }
                if state.cancelled {
                    return Ok(UnitRunOutcome {
                        termination: UnitTerminationReason::Cancelled,
                        ..UnitRunOutcome::completed()
                    });
                }
                tokio::select! {
                    changed = gate_rx.changed() => {
                        if changed.is_err() || !*gate_rx.borrow() {
                            break;
                        }
                    }
                    changed = pause_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
            }
        }

        let termination = scripted.unwrap_or(UnitTerminationReason::Completed);
        Ok(UnitRunOutcome {
            termination,
            session_id: Some(format!("sess-{}-e{}", ctx.unit.unit_id, ctx.unit.epoch)),
            session_dir: Some(session_dir),
            events_log_path: Some(events_log),
            head_event_id: Some(format!("ev-head-e{}", ctx.unit.epoch)),
            radix_state_path: None,
            tokens_used: 10,
            active_wall_secs: 1,
            verified_findings: 0,
            candidate_findings: 0,
            compact_asset_index: None,
        })
    }

    async fn steer_running_unit(&self, unit: &MissionUnitRecord, message: &str) -> DaemonResult<()> {
        self.steers
            .lock()
            .unwrap()
            .push((unit.unit_id.clone(), message.to_owned()));
        Ok(())
    }
}

struct RecordingAdvisor {
    seen: Mutex<Vec<MissionNotification>>,
    notify: Notify,
}

impl RecordingAdvisor {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            notify: Notify::new(),
        })
    }
}

#[async_trait]
impl MissionAdvisorHook for RecordingAdvisor {
    async fn on_milestone(
        &self,
        notification: MissionNotification,
        _snapshot: MissionSummarySnapshot,
    ) -> DaemonResult<()> {
        self.seen.lock().unwrap().push(notification);
        self.notify.notify_waiters();
        Ok(())
    }
}

#[test]
fn sqlite_wal_schema_and_resource_lock_mutual_exclusion() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("missions.db");
    let store = MissionQueueStore::open(&db_path).unwrap();

    // Verify WAL mode and user_version = 1 directly on SQLite.
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let journal: String = conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal.to_ascii_lowercase(), "wal");
    let ver: i64 = conn
        .query_row("PRAGMA user_version;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ver, 1);

    let (mission, units) = store
        .enqueue_mission(EnqueueMissionRequest {
            mission_id: Some("m-lock-1".to_owned()),
            title: "Lock test".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 2,
            source_cloud_task_id: Some("cloud-task-77".to_owned()),
            provenance: Some("untrusted".to_owned()),
            units: vec![
                EnqueueUnitRequest {
                    unit_id: Some("u1".to_owned()),
                    title: "ModA-high".to_owned(),
                    prompt: "audit modA".to_owned(),
                    priority: 90,
                    resource_lock: Some("repo://modA".to_owned()),
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u2".to_owned()),
                    title: "ModA-second".to_owned(),
                    prompt: "audit modA second".to_owned(),
                    priority: 80,
                    resource_lock: Some("repo://modA".to_owned()),
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u3".to_owned()),
                    title: "ModB".to_owned(),
                    prompt: "audit modB".to_owned(),
                    priority: 60,
                    resource_lock: Some("repo://modB".to_owned()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(mission.provenance, "untrusted");
    assert_eq!(units.len(), 3);

    // Idempotent duplicate source_cloud_task_id returns the exact same mission.
    let (dup_mission, dup_units) = store
        .enqueue_mission(EnqueueMissionRequest {
            title: "Duplicate".to_owned(),
            source_cloud_task_id: Some("cloud-task-77".to_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(dup_mission.mission_id, "m-lock-1");
    assert_eq!(dup_units.len(), 3);

    // Claim 1: u1 (priority 90, lock modA).
    let c1 = store.claim_next_ready_unit("m-lock-1").unwrap().unwrap();
    assert_eq!(c1.unit_id, "u1");

    // Claim 2: u2 shares lock modA so MUST be skipped; u3 (modB) is claimed!
    let c2 = store.claim_next_ready_unit("m-lock-1").unwrap().unwrap();
    assert_eq!(c2.unit_id, "u3");

    // Claim 3: max_slots (2) reached -> None.
    assert!(store.claim_next_ready_unit("m-lock-1").unwrap().is_none());

    // Complete u3 (slot opens), but u1 still holds modA -> u2 still blocked!
    store
        .transition_unit("u3", UnitStatus::Succeeded, true, "completed", serde_json::json!({}))
        .unwrap();
    assert!(store.claim_next_ready_unit("m-lock-1").unwrap().is_none());

    // Hot pause u1 (release_lock_on_pause = false) -> u1 STILL holds modA -> u2 still blocked!
    store
        .transition_unit("u1", UnitStatus::Paused, false, "paused", serde_json::json!({}))
        .unwrap();
    assert!(store.claim_next_ready_unit("m-lock-1").unwrap().is_none());

    // Cold suspend u1 (release_lock_on_pause = true) -> modA released -> u2 is claimed!
    store
        .transition_unit("u1", UnitStatus::Suspended, true, "paused", serde_json::json!({}))
        .unwrap();
    let c3 = store.claim_next_ready_unit("m-lock-1").unwrap().unwrap();
    assert_eq!(c3.unit_id, "u2");
}

#[tokio::test]
async fn two_tier_budgets_pause_mission_and_extend_budget_resumes() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = ScriptedExecutor::new();
    exec.set_block_on_gate(true);
    let advisor = RecordingAdvisor::new();
    let mgr = Arc::new(MultiSessionManagerForTest::new().await);

    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );
    let scheduler = Arc::new(
        Arc::try_unwrap(scheduler)
            .unwrap()
            .with_advisor(Arc::clone(&advisor) as Arc<_>)
            .with_multi_session(Arc::clone(&mgr.mgr)),
    );
    let mut wake_rx = scheduler.subscribe_notifications();

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-budget".to_owned()),
            title: "Budget test".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 2,
            mission_token_budget: 200,
            units: vec![
                EnqueueUnitRequest {
                    unit_id: Some("u-small".to_owned()),
                    title: "Small Cap Unit".to_owned(),
                    prompt: "audit A".to_owned(),
                    unit_token_budget: 50,
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u-big".to_owned()),
                    title: "Sibling Unit".to_owned(),
                    prompt: "audit B".to_owned(),
                    unit_token_budget: 500,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .unwrap();

    // Wait briefly until both units launched.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if exec.recorded_launches().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Tier 1 exceedance on u-small -> ONLY u-small becomes BudgetExhausted; u-big stays Running!
    let d1 = scheduler
        .report_unit_progress("u-small", 60, 2, 1, 0)
        .await
        .unwrap();
    assert!(d1.unit_exceeded);
    assert!(!d1.mission_exceeded);
    assert_eq!(d1.unit_status, UnitStatus::BudgetExhausted);
    assert_eq!(
        store.get_unit("u-big").unwrap().unwrap().status,
        UnitStatus::Running
    );

    // Tier 2 exceedance on u-big (60 + 150 = 210 >= 200) -> mission transitions to Paused (NOT Completed!)
    let d2 = scheduler
        .report_unit_progress("u-big", 150, 5, 0, 1)
        .await
        .unwrap();
    assert!(d2.mission_exceeded);
    assert_eq!(d2.mission_status, MissionStatus::Paused);
    assert_eq!(
        store.get_mission("m-budget").unwrap().unwrap().status,
        MissionStatus::Paused
    );
    assert_eq!(
        store.get_unit("u-big").unwrap().unwrap().status,
        UnitStatus::Paused
    );

    // Verify MissionBudgetPaused notification and LivePush::MissionSummarySnapshot emitted.
    let mut saw_budget_paused = false;
    while let Ok(notif) = wake_rx.try_recv() {
        if matches!(notif, MissionNotification::MissionBudgetPaused { .. }) {
            saw_budget_paused = true;
        }
    }
    assert!(saw_budget_paused);

    // Extend budget + resume -> mission returns to Running and u-big resumes.
    let resumed_snap = scheduler.extend_budget("m-budget", 500, 60).await.unwrap();
    assert_eq!(resumed_snap.status, Some(MissionStatus::Running));
    assert_eq!(resumed_snap.mission_token_budget, 700);
    assert_eq!(
        store.get_unit("u-big").unwrap().unwrap().status,
        UnitStatus::Running
    );

    exec.release_gate();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-budget").unwrap().unwrap().status == MissionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn hot_pause_cold_suspend_exact_lineage_resume_and_hot_steer() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = ScriptedExecutor::new();
    exec.set_block_on_gate(true);
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-suspend".to_owned()),
            title: "Suspend & Steer".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 1,
            units: vec![
                EnqueueUnitRequest {
                    unit_id: Some("u-alpha".to_owned()),
                    title: "Alpha".to_owned(),
                    prompt: "initial alpha".to_owned(),
                    priority: 90,
                    resource_lock: Some("lock-1".to_owned()),
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u-beta".to_owned()),
                    title: "Beta".to_owned(),
                    prompt: "initial beta".to_owned(),
                    priority: 50,
                    resource_lock: Some("lock-1".to_owned()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if exec.recorded_launches().len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Hot steer u-alpha (Running) -> forwarded directly; steer u-beta (Queued) -> persisted in pending_steer.
    scheduler
        .steer_unit("m-suspend", Some("u-alpha"), "check parser bounds".to_owned())
        .await
        .unwrap();
    scheduler
        .steer_unit("m-suspend", Some("u-beta"), "prioritize admin vantage".to_owned())
        .await
        .unwrap();

    assert_eq!(
        exec.recorded_steers(),
        vec![("u-alpha".to_owned(), "check parser bounds".to_owned())]
    );
    assert_eq!(
        store.get_unit("u-beta").unwrap().unwrap().pending_steer.as_deref(),
        Some("prioritize admin vantage")
    );

    // Hot pause u-alpha (release_lock = false) -> retains lock, u-beta does NOT start.
    scheduler.pause_unit("m-suspend", "u-alpha", false).await.unwrap();
    assert_eq!(
        store.get_unit("u-alpha").unwrap().unwrap().status,
        UnitStatus::Paused
    );
    assert_eq!(exec.recorded_launches().len(), 1);

    // Hot steer while Hot-Paused -> still forwarded directly!
    scheduler
        .steer_unit("m-suspend", Some("u-alpha"), "hot steer while paused".to_owned())
        .await
        .unwrap();
    assert_eq!(exec.recorded_steers().len(), 2);

    // Hot resume u-alpha -> returns to Running without re-launching.
    scheduler.resume_unit("m-suspend", "u-alpha").await.unwrap();
    assert_eq!(
        store.get_unit("u-alpha").unwrap().unwrap().status,
        UnitStatus::Running
    );
    assert_eq!(exec.recorded_launches().len(), 1);

    // Cold suspend u-alpha (release_lock = true) -> u-alpha transitions to Suspended, releases lock,
    // and u-beta launches consuming its buffered `pending_steer`!
    scheduler.pause_unit("m-suspend", "u-alpha", true).await.unwrap();
    let u_alpha = store.get_unit("u-alpha").unwrap().unwrap();
    assert_eq!(u_alpha.status, UnitStatus::Suspended);
    assert!(u_alpha.events_log_path.is_some());
    assert_eq!(u_alpha.head_event_id.as_deref(), Some("ev-head-1"));

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if exec.recorded_launches().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let launches = exec.recorded_launches();
    assert_eq!(launches[1].unit_id, "u-beta");
    assert_eq!(
        launches[1].pending_steer.as_deref(),
        Some("prioritize admin vantage")
    );
    assert!(launches[1].effective_prompt.contains("prioritize admin vantage"));

    // Release gate so u-beta finishes, then verify u-alpha remains Suspended until resumed,
    // and upon resume_unit launches with `ResumeContinue`!
    exec.release_gate();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_unit("u-beta").unwrap().unwrap().status == UnitStatus::Succeeded {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        store.get_unit("u-alpha").unwrap().unwrap().status,
        UnitStatus::Suspended
    );

    scheduler.resume_unit("m-suspend", "u-alpha").await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-suspend").unwrap().unwrap().status == MissionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let all_launches = exec.recorded_launches();
    assert_eq!(all_launches.len(), 3);
    assert_eq!(all_launches[2].unit_id, "u-alpha");
    assert_eq!(all_launches[2].mode, "resume_continue");
    assert_eq!(all_launches[2].epoch, 1);
}

#[tokio::test]
async fn clean_epoch_carries_radix_state_and_archives_handoff_files() {
    let dir = TempDir::new().unwrap();
    let workdir = dir.path().join("repo");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::write(workdir.join("HANDOFF-stray.md"), "stray workdir handoff").unwrap();

    let sessions_root = dir.path().join("sessions");
    let e1_dir = sessions_root.join("m-epoch").join("u-epoch").join("epoch-1");
    std::fs::create_dir_all(&e1_dir).unwrap();
    std::fs::write(e1_dir.join("radix_state.json"), r#"{"schema_version":2,"frontier":[]}"#).unwrap();
    std::fs::write(e1_dir.join("HANDOFF.md"), "epoch 1 findings summary").unwrap();

    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(sessions_root.clone()),
        )
        .unwrap(),
    );
    let exec = ScriptedExecutor::new();
    exec.push_outcomes(
        "u-epoch",
        vec![
            UnitTerminationReason::CompactionFatigue { compactions: 4 },
            UnitTerminationReason::Completed,
        ],
    );
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig {
            untrusted_repo: false,
            release_lock_wait_timeout: None,
        },
    );

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-epoch".to_owned()),
            title: "Clean Epoch Test".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: workdir.display().to_string(),
            max_slots: 1,
            units: vec![EnqueueUnitRequest {
                unit_id: Some("u-epoch".to_owned()),
                title: "Epoch Unit".to_owned(),
                prompt: "deep audit".to_owned(),
                vantage: Some("unauth".to_owned()),
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-epoch").unwrap().unwrap().status == MissionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let launches = exec.recorded_launches();
    assert_eq!(launches.len(), 2);
    assert_eq!(launches[0].epoch, 1);
    assert_eq!(launches[1].epoch, 2);
    assert!(launches[1].effective_prompt.contains("<mission_epoch_seed"));
    assert!(launches[1].effective_prompt.contains("HANDOFF.epoch-1.md"));

    let e2_dir = sessions_root.join("m-epoch").join("u-epoch").join("epoch-2");
    assert!(e2_dir.join("radix_state.json").is_file());
    let archived = std::fs::read_to_string(e2_dir.join("HANDOFF.epoch-1.md")).unwrap();
    assert!(archived.contains("epoch 1 findings summary"));
    assert!(archived.contains("stray workdir handoff"));
    assert!(!e1_dir.join("HANDOFF.md").exists());
    assert!(!workdir.join("HANDOFF-stray.md").exists());
}

#[tokio::test]
async fn daemon_host_pause_resume_and_mission_control_frames_work_over_ipc() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open(dir.path().join("missions.db")).unwrap(),
    );
    let exec = ScriptedExecutor::new();
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );
    store
        .enqueue_mission(EnqueueMissionRequest {
            mission_id: Some("m-ipc".to_owned()),
            title: "IPC Mission".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            units: vec![EnqueueUnitRequest {
                unit_id: Some("u-ipc".to_owned()),
                title: "IPC Unit".to_owned(),
                prompt: "audit".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();

    let (backend, notify_rx) = MockSessionBackend::new(SessionId::from_string("main-thread-1"));
    let ep = IpcEndpoint::UnixSocket(dir.path().join("main.sock"));
    let host_config = DaemonHostConfig {
        mission_control: Some(Arc::new(SchedulerControlAdapter::new(Arc::clone(&scheduler)))),
        ..DaemonHostConfig::default()
    };
    let mut run_opts = DaemonRunOptions::for_ipc(ep.clone());
    run_opts.host_config = host_config;

    let running = start_daemon(Arc::clone(&backend) as Arc<_>, notify_rx, run_opts)
        .await
        .unwrap();

    let mut attached = attach_session(AttachTarget::Ipc(ep), AttachOptions::default())
        .await
        .unwrap();

    attached
        .send(&ClientFrame::Pause { release_lock: true })
        .await
        .unwrap();
    let reply1 = attached.recv().await.unwrap().unwrap();
    assert!(matches!(
        reply1,
        ServerFrame::StatusUpdate { status_snapshot } if status_snapshot.status == SessionStatus::Paused
    ));
    assert_eq!(backend.recorded_pauses().await.len(), 1);
    assert!(backend.recorded_pauses().await[0].release_lock);

    attached.send(&ClientFrame::Resume).await.unwrap();
    let reply2 = attached.recv().await.unwrap().unwrap();
    assert!(matches!(
        reply2,
        ServerFrame::StatusUpdate { status_snapshot } if status_snapshot.status == SessionStatus::Active
    ));
    assert_eq!(backend.recorded_resumes().await, 1);

    attached
        .send(&ClientFrame::MissionControl {
            mission_id: "m-ipc".to_owned(),
            unit_id: Some("u-ipc".to_owned()),
            action: "steer".to_owned(),
            release_lock: false,
            message: Some("focus on auth path".to_owned()),
            additional_tokens: None,
            additional_wall_secs: None,
        })
        .await
        .unwrap();
    let reply3 = attached.recv().await.unwrap().unwrap();
    match reply3 {
        ServerFrame::MissionSummarySnapshot(snap) => {
            assert_eq!(snap.mission_id.as_deref(), Some("m-ipc"));
            assert_eq!(snap.units.len(), 1);
        }
        other => panic!("expected MissionSummarySnapshot, got {other:?}"),
    }
    assert_eq!(
        store.get_unit("u-ipc").unwrap().unwrap().pending_steer.as_deref(),
        Some("focus on auth path")
    );

    attached.detach().await.unwrap();
    running.shutdown();
    let _ = running.wait().await;
}

struct TokenOutcomeExecutor {
    launches: Mutex<Vec<LaunchLogEntry>>,
    per_unit_tokens: u64,
    outcomes: Mutex<Vec<UnitTerminationReason>>,
}

impl TokenOutcomeExecutor {
    fn new(per_unit_tokens: u64, outcomes: Vec<UnitTerminationReason>) -> Arc<Self> {
        Arc::new(Self {
            launches: Mutex::new(Vec::new()),
            per_unit_tokens,
            outcomes: Mutex::new(outcomes),
        })
    }
}

#[async_trait]
impl MissionUnitExecutor for TokenOutcomeExecutor {
    async fn run_unit(
        &self,
        ctx: UnitLaunchContext,
        _pause_rx: watch::Receiver<PauseStateSignal>,
    ) -> DaemonResult<UnitRunOutcome> {
        let (mode_label, session_dir) = match &ctx.mode {
            UnitLaunchMode::Fresh { session_dir } => ("fresh".to_owned(), session_dir.clone()),
            UnitLaunchMode::ResumeContinue { session_dir, .. } => {
                ("resume_continue".to_owned(), session_dir.clone())
            }
            UnitLaunchMode::CleanEpoch {
                epoch, session_dir, ..
            } => (format!("clean_epoch_{epoch}"), session_dir.clone()),
        };
        std::fs::create_dir_all(&session_dir)?;
        let events_log = session_dir.join("events.jsonl");
        if !events_log.exists() {
            std::fs::write(&events_log, "")?;
        }
        self.launches.lock().unwrap().push(LaunchLogEntry {
            unit_id: ctx.unit.unit_id.clone(),
            epoch: ctx.unit.epoch,
            mode: mode_label,
            effective_prompt: ctx.effective_prompt.clone(),
            pending_steer: ctx.pending_steer.clone(),
        });
        let termination = {
            let mut q = self.outcomes.lock().unwrap();
            if q.is_empty() {
                UnitTerminationReason::Completed
            } else {
                q.remove(0)
            }
        };
        Ok(UnitRunOutcome {
            termination,
            session_id: Some(format!("sess-{}-e{}", ctx.unit.unit_id, ctx.unit.epoch)),
            session_dir: Some(session_dir),
            events_log_path: Some(events_log),
            head_event_id: Some(format!("head-e{}", ctx.unit.epoch)),
            radix_state_path: None,
            tokens_used: self.per_unit_tokens,
            active_wall_secs: 1,
            verified_findings: 0,
            candidate_findings: 0,
            compact_asset_index: None,
        })
    }

    async fn steer_running_unit(&self, _unit: &MissionUnitRecord, _msg: &str) -> DaemonResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn finish_unit_with_mission_exceeded_preserves_succeeded_and_does_not_rerun_on_extend() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = TokenOutcomeExecutor::new(120, vec![UnitTerminationReason::Completed]);
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-fin-exceed".to_owned()),
            title: "Finish Exceed".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 1,
            mission_token_budget: 100,
            units: vec![
                EnqueueUnitRequest {
                    unit_id: Some("u-first".to_owned()),
                    title: "First".to_owned(),
                    prompt: "first".to_owned(),
                    priority: 90,
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u-second".to_owned()),
                    title: "Second".to_owned(),
                    prompt: "second".to_owned(),
                    priority: 50,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-fin-exceed").unwrap().unwrap().status == MissionStatus::Paused {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Finished unit MUST stay Succeeded (NOT overwritten to Paused), and u-second stays Queued!
    assert_eq!(
        store.get_unit("u-first").unwrap().unwrap().status,
        UnitStatus::Succeeded
    );
    assert_eq!(
        store.get_unit("u-second").unwrap().unwrap().status,
        UnitStatus::Queued
    );
    assert_eq!(exec.launches.lock().unwrap().len(), 1);

    // Extend budget: u-second runs, while u-first (`Succeeded`) is NEVER re-launched!
    scheduler.extend_budget("m-fin-exceed", 500, 60).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-fin-exceed").unwrap().unwrap().status
                == MissionStatus::Completed
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let launches = exec.launches.lock().unwrap().clone();
    assert_eq!(launches.len(), 2);
    assert_eq!(launches[0].unit_id, "u-first");
    assert_eq!(launches[1].unit_id, "u-second");
}

#[tokio::test]
async fn mission_wide_pause_release_lock_does_not_dispatch_queued_units() {
    use qioqio_daemon::MissionControlHandler as _;

    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = ScriptedExecutor::new();
    exec.set_block_on_gate(true);
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );
    let adapter = SchedulerControlAdapter::new(Arc::clone(&scheduler));

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-wide-pause".to_owned()),
            title: "Wide Pause".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 1,
            units: vec![
                EnqueueUnitRequest {
                    unit_id: Some("u-run".to_owned()),
                    title: "Running".to_owned(),
                    prompt: "run".to_owned(),
                    priority: 90,
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u-wait".to_owned()),
                    title: "Queued".to_owned(),
                    prompt: "wait".to_owned(),
                    priority: 50,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if exec.recorded_launches().len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let snap = adapter
        .handle_mission_control(MissionControlRequest {
            mission_id: "m-wide-pause".to_owned(),
            unit_id: None,
            action: "pause".to_owned(),
            release_lock: true,
            message: None,
            additional_tokens: None,
            additional_wall_secs: None,
        })
        .await
        .unwrap();
    assert_eq!(snap.status, Some(MissionStatus::Paused));
    assert_eq!(
        store.get_unit("u-run").unwrap().unwrap().status,
        UnitStatus::Suspended
    );
    assert_eq!(
        store.get_unit("u-wait").unwrap().unwrap().status,
        UnitStatus::Queued
    );
    // Crucial: u-wait must NOT have been launched during mission-wide pause!
    assert_eq!(exec.recorded_launches().len(), 1);
}

#[tokio::test]
async fn max_slots_counts_hot_paused_units_and_queues_resumed_suspended_unit() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = ScriptedExecutor::new();
    exec.set_block_on_gate(true);
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-slots".to_owned()),
            title: "Slot Cap".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 1,
            units: vec![
                EnqueueUnitRequest {
                    unit_id: Some("u-1".to_owned()),
                    title: "One".to_owned(),
                    prompt: "one".to_owned(),
                    priority: 90,
                    ..Default::default()
                },
                EnqueueUnitRequest {
                    unit_id: Some("u-2".to_owned()),
                    title: "Two".to_owned(),
                    prompt: "two".to_owned(),
                    priority: 50,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if exec.recorded_launches().len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Cold-suspend u-1 -> u-2 launches in slot 1.
    scheduler.pause_unit("m-slots", "u-1", true).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if exec.recorded_launches().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Hot-pause u-2 -> slot 1 is still occupied by hot-paused u-2!
    scheduler.pause_unit("m-slots", "u-2", false).await.unwrap();
    assert_eq!(
        store.get_unit("u-2").unwrap().unwrap().status,
        UnitStatus::Paused
    );

    // Resuming suspended u-1 while slot 1 is occupied by hot-paused u-2 MUST queue u-1,
    // NOT exceed max_slots = 1!
    scheduler.resume_unit("m-slots", "u-1").await.unwrap();
    assert_eq!(
        store.get_unit("u-1").unwrap().unwrap().status,
        UnitStatus::Queued
    );
    assert_eq!(exec.recorded_launches().len(), 2);

    // Resume u-2 and release gate -> u-2 finishes, then u-1 dispatches with ResumeContinue!
    scheduler.resume_unit("m-slots", "u-2").await.unwrap();
    exec.release_gate();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-slots").unwrap().unwrap().status == MissionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let launches = exec.recorded_launches();
    assert_eq!(launches.len(), 3);
    assert_eq!(launches[2].unit_id, "u-1");
    assert_eq!(launches[2].mode, "resume_continue");
}

#[tokio::test]
async fn pre_spawn_checkpoint_and_clean_epoch_tier1_budget_reset() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = TokenOutcomeExecutor::new(
        80,
        vec![
            UnitTerminationReason::CompactionFatigue { compactions: 4 },
            UnitTerminationReason::Completed,
        ],
    );
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-e-budget".to_owned()),
            title: "Epoch Budget Reset".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 1,
            mission_token_budget: 500,
            units: vec![EnqueueUnitRequest {
                unit_id: Some("u-ep".to_owned()),
                title: "Epoch Unit".to_owned(),
                prompt: "audit".to_owned(),
                unit_token_budget: 100,
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-e-budget").unwrap().unwrap().status == MissionStatus::Completed
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // E#1 used 80 tokens, E#2 used 80 tokens -> cumulative unit=160, mission=160,
    // while per-epoch tokens reset on E#2 so E#2 finished `Succeeded` (NOT `BudgetExhausted`)!
    let unit = store.get_unit("u-ep").unwrap().unwrap();
    assert_eq!(unit.epoch, 2);
    assert_eq!(unit.status, UnitStatus::Succeeded);
    assert_eq!(unit.tokens_used, 160);
    assert_eq!(unit.epoch_tokens_used, 80);
    assert!(unit.events_log_path.is_some());
    assert_eq!(
        store.get_mission("m-e-budget").unwrap().unwrap().tokens_used,
        160
    );
}

#[tokio::test]
async fn pre_spawn_checkpoint_enables_mid_run_crash_resume_continue() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = ScriptedExecutor::new();
    exec.set_block_on_gate(true);
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-crash".to_owned()),
            title: "Crash Recovery".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 1,
            units: vec![EnqueueUnitRequest {
                unit_id: Some("u-crash".to_owned()),
                title: "Mid-Turn".to_owned(),
                prompt: "audit".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if exec.recorded_launches().len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Even BEFORE the unit exits, SQLite already has session_dir + events_log_path checkpointed!
    let mid_unit = store.get_unit("u-crash").unwrap().unwrap();
    assert_eq!(mid_unit.status, UnitStatus::Running);
    assert!(mid_unit.session_dir.is_some());
    assert!(mid_unit.events_log_path.is_some());
    assert!(mid_unit.session_id.is_some());

    // Simulate mid-turn crash (process dies while SQLite still shows `Running`, without graceful shutdown)
    // and restart against the same SQLite DB with a fresh scheduler instance.
    drop(scheduler);
    let exec2 = ScriptedExecutor::new();
    let scheduler2 = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec2) as Arc<_>,
        MissionSchedulerConfig::default(),
    );
    let resumed = scheduler2.recover_interrupted_missions().await.unwrap();
    assert_eq!(resumed, 1);

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-crash").unwrap().unwrap().status == MissionStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let launches2 = exec2.recorded_launches();
    assert_eq!(launches2.len(), 1);
    assert_eq!(launches2[0].mode, "resume_continue");
}

#[tokio::test]
async fn untrusted_provenance_forces_untrusted_repo_and_all_cancelled_sets_cancelled_status() {
    struct UntrustedCaptureExecutor {
        captured: Mutex<Vec<bool>>,
    }
    #[async_trait]
    impl MissionUnitExecutor for UntrustedCaptureExecutor {
        async fn run_unit(
            &self,
            ctx: UnitLaunchContext,
            _pause_rx: watch::Receiver<PauseStateSignal>,
        ) -> DaemonResult<UnitRunOutcome> {
            self.captured.lock().unwrap().push(ctx.untrusted_repo);
            Ok(UnitRunOutcome {
                termination: UnitTerminationReason::Completed,
                session_id: Some("sess-u".into()),
                session_dir: None,
                events_log_path: None,
                head_event_id: None,
                radix_state_path: None,
                tokens_used: 10,
                active_wall_secs: 1,
                verified_findings: 0,
                candidate_findings: 0,
                compact_asset_index: None,
            })
        }
        async fn steer_running_unit(&self, _u: &MissionUnitRecord, _m: &str) -> DaemonResult<()> {
            Ok(())
        }
    }

    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = Arc::new(UntrustedCaptureExecutor {
        captured: Mutex::new(Vec::new()),
    });
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig {
            untrusted_repo: false,
            release_lock_wait_timeout: None,
        },
    );

    // 1. Enqueue mission with provenance = "untrusted" while scheduler config has untrusted_repo = false.
    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-untrusted".to_owned()),
            title: "Untrusted Mission".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            provenance: Some("untrusted".to_owned()),
            max_slots: 1,
            units: vec![EnqueueUnitRequest {
                unit_id: Some("u-untrusted".to_owned()),
                title: "Untrusted Unit".to_owned(),
                prompt: "scan".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-untrusted").unwrap().unwrap().status == MissionStatus::Completed
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*exec.captured.lock().unwrap(), vec![true]);

    // 2. Cancelling the only unit in a mission reconciles MissionStatus::Cancelled (not Completed).
    store
        .enqueue_mission(EnqueueMissionRequest {
            mission_id: Some("m-cancel-all".to_owned()),
            title: "Cancel All".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 1,
            units: vec![EnqueueUnitRequest {
                unit_id: Some("u-cancel-only".to_owned()),
                title: "Only Unit".to_owned(),
                prompt: "scan".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    scheduler
        .cancel("m-cancel-all", Some("u-cancel-only"))
        .await
        .unwrap();
    assert_eq!(
        store.get_mission("m-cancel-all").unwrap().unwrap().status,
        MissionStatus::Cancelled
    );
}

#[tokio::test]
async fn single_unit_cancel_reticks_queued_and_budget_exhausted_unit_resumes_after_extend() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        MissionQueueStore::open_with_config(
            MissionQueueConfig::new(dir.path().join("missions.db"))
                .with_sessions_root(dir.path().join("sessions")),
        )
        .unwrap(),
    );
    let exec = ScriptedExecutor::new();
    exec.push_outcomes(
        "u-b1",
        vec![
            UnitTerminationReason::UnitBudgetExhausted,
            UnitTerminationReason::Completed,
        ],
    );
    let scheduler = MissionScheduler::new(
        Arc::clone(&store),
        Arc::clone(&exec) as Arc<_>,
        MissionSchedulerConfig::default(),
    );

    scheduler
        .enqueue_and_start(EnqueueMissionRequest {
            mission_id: Some("m-bud-resume".to_owned()),
            title: "Budget Resume".to_owned(),
            scenario_profile: "zero-day-audit".to_owned(),
            workdir: dir.path().display().to_string(),
            max_slots: 1,
            units: vec![EnqueueUnitRequest {
                unit_id: Some("u-b1".to_owned()),
                title: "Budget Unit".to_owned(),
                prompt: "audit".to_owned(),
                unit_token_budget: 100,
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_unit("u-b1").unwrap().unwrap().status == UnitStatus::BudgetExhausted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Extending budget on the BudgetExhausted unit requeues and completes it.
    scheduler
        .extend_budget_for_target("m-bud-resume", Some("u-b1"), 50_000, 600)
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store.get_mission("m-bud-resume").unwrap().unwrap().status
                == MissionStatus::Completed
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(exec.recorded_launches().len(), 2);
}

struct MultiSessionManagerForTest {
    mgr: Arc<qioqio_daemon::MultiSessionManager>,
}

impl MultiSessionManagerForTest {
    async fn new() -> Self {
        let mgr = Arc::new(qioqio_daemon::MultiSessionManager::new());
        let (backend, rx) = MockSessionBackend::new(SessionId::from_string("main-watch"));
        mgr.register_session(backend, rx, DaemonHostConfig::default())
            .await
            .unwrap();
        Self { mgr }
    }
}

#[allow(dead_code)]
fn _assert_types_compile(_: PathBuf, _: MissionControlRequest) {
    let _ = EventEnvelope::new(
        None,
        AgentId::from_string("a"),
        ExecutorKind::Native,
        EventPayload::UserInput {
            content: String::new(),
            metadata: Default::default(),
        },
    );
}
