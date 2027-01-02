//! CLI and Main-Thread wiring for `qioqio-harness mission` and `mission_*` tools.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use async_trait::async_trait;
use qioqio_daemon::{
    AttachOptions, AttachTarget, ClientFrame, EnqueueMissionRequest, EnqueueUnitRequest,
    HostedSessionsSnapshot, IpcEndpoint, MissionControlAction, MissionQueueStore, MissionStatus,
    MissionSummarySnapshot, ServerFrame, UnitStatus, attach_session,
    default_mission_control_ipc_endpoint, default_missions_db_path, default_session_registry_path,
};
use qioqio_tools::{
    MissionControlClient, MissionControlParams, MissionEnqueueParams, MissionStatusParams,
};
use serde_json::{Value, json};

use crate::commands::{MissionArgs, MissionCommand};

fn discover_qioqiod_ipc_endpoints() -> Vec<IpcEndpoint> {
    let mut endpoints = Vec::new();
    let qioqio_home = std::env::var("QIOQIO_HOME").ok();
    let home = std::env::var("HOME").ok();
    endpoints.push(default_mission_control_ipc_endpoint(
        qioqio_home.as_deref(),
        home.as_deref(),
    ));
    if let Some(raw) = std::env::var("QIOQIO_DAEMON_IPC")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    {
        endpoints.push(IpcEndpoint::from_target_string(&raw));
    }
    let reg_path = default_session_registry_path(qioqio_home.as_deref(), home.as_deref());
    if let Ok(raw) = std::fs::read_to_string(&reg_path)
        && let Ok(snap) = serde_json::from_str::<HostedSessionsSnapshot>(&raw)
    {
        for rec in snap.sessions {
            if let Some(target) = rec.ipc_target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                endpoints.push(IpcEndpoint::from_target_string(target));
            }
        }
    }
    endpoints
}

fn should_notify_default_daemon_for_db(db_path: &Path) -> bool {
    if std::env::var_os("QIOQIO_MISSION_CONTROL_IPC").is_some_and(|v| !v.is_empty())
        || std::env::var_os("QIOQIO_DAEMON_IPC").is_some_and(|v| !v.is_empty())
    {
        return true;
    }
    let qioqio_home = std::env::var("QIOQIO_HOME").ok();
    let home = std::env::var("HOME").ok();
    let default_db = default_missions_db_path(qioqio_home.as_deref(), home.as_deref());
    let lhs = std::fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    let rhs = std::fs::canonicalize(&default_db).unwrap_or(default_db);
    lhs == rhs
}

async fn try_notify_qioqiod_mission_control(
    db_path: &Path,
    action: &str,
    req: &MissionControlParams,
) -> Option<MissionSummarySnapshot> {
    if !should_notify_default_daemon_for_db(db_path) {
        return None;
    }
    let mid = req.mission_id.trim();
    if mid.is_empty() {
        return None;
    }
    for ep in discover_qioqiod_ipc_endpoints() {
        let Ok(Ok(mut attached)) = tokio::time::timeout(
            Duration::from_millis(250),
            attach_session(
                AttachTarget::Ipc(ep),
                AttachOptions {
                    subscribe_from_seq: u64::MAX,
                    ..AttachOptions::default()
                },
            ),
        )
        .await
        else {
            continue;
        };
        let send_res = attached
            .send(&ClientFrame::MissionControl {
                mission_id: mid.to_owned(),
                unit_id: req.unit_id.clone(),
                action: action.to_owned(),
                release_lock: req.release_lock,
                message: req.message.clone(),
                additional_tokens: req.additional_tokens,
                additional_wall_secs: req.additional_wall_secs,
            })
            .await;
        if send_res.is_err() {
            let _ = attached.detach().await;
            continue;
        }
        let reply = tokio::time::timeout(Duration::from_millis(2500), async {
            loop {
                match attached.recv().await {
                    Ok(Some(ServerFrame::MissionSummarySnapshot(snap))) => return Some(snap),
                    Ok(Some(ServerFrame::Error { .. })) | Ok(None) | Err(_) => return None,
                    Ok(Some(_)) => continue,
                }
            }
        })
        .await
        .ok()
        .flatten();
        let _ = attached.detach().await;
        if reply.is_some() {
            return reply;
        }
    }
    None
}

/// Resolves the SQLite WAL Mission Queue database path (`--db-path` > `QIOQIO_MISSIONS_DB` > `$QIOQIO_HOME/missions.db`).
pub fn resolve_missions_db_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return p.to_path_buf();
    }
    if let Some(env_p) = std::env::var_os("QIOQIO_MISSIONS_DB").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_p);
    }
    let qioqio_home = std::env::var("QIOQIO_HOME").ok();
    let home = std::env::var("HOME").ok();
    default_missions_db_path(qioqio_home.as_deref(), home.as_deref())
}

/// [`MissionControlClient`] backed directly by the local SQLite WAL [`MissionQueueStore`].
#[derive(Clone)]
pub struct LocalMissionControlClient {
    db_path: PathBuf,
    default_workdir: PathBuf,
}

impl LocalMissionControlClient {
    #[must_use]
    pub fn new(db_path: PathBuf, default_workdir: PathBuf) -> Self {
        Self {
            db_path,
            default_workdir,
        }
    }

    fn open_store(&self) -> Result<MissionQueueStore, String> {
        MissionQueueStore::open(&self.db_path).map_err(|e| e.to_string())
    }
}

#[async_trait]
impl MissionControlClient for LocalMissionControlClient {
    async fn enqueue(&self, req: MissionEnqueueParams) -> Result<Value, String> {
        let store = self.open_store()?;
        if let Some(mid) = req
            .mission_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let unit = store
                .enqueue_unit(
                    mid,
                    EnqueueUnitRequest {
                        unit_id: None,
                        title: req.title,
                        prompt: req.prompt,
                        priority: req.priority.unwrap_or(50),
                        resource_lock: req.resource_lock,
                        vantage: req.vantage,
                        unit_token_budget: req.unit_token_budget.unwrap_or(0),
                        unit_wall_budget_secs: req.unit_wall_budget_secs.unwrap_or(0),
                    },
                )
                .map_err(|e| e.to_string())?;
            let snap = store.snapshot(Some(mid), Vec::new()).map_err(|e| e.to_string())?;
            let wake_req = MissionControlParams {
                mission_id: mid.to_owned(),
                action: "tick".to_owned(),
                ..MissionControlParams::default()
            };
            let live_snap =
                try_notify_qioqiod_mission_control(&self.db_path, "tick", &wake_req).await;
            return Ok(json!({
                "mission_id": mid,
                "unit": unit,
                "snapshot": live_snap.or(snap),
            }));
        }

        let scenario = req
            .scenario_profile
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "zero-day-audit".to_owned());
        let workdir = req
            .workdir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.default_workdir.display().to_string());
        let (mission, units) = store
            .enqueue_mission(EnqueueMissionRequest {
                mission_id: None,
                title: req.title.clone(),
                scenario_profile: scenario,
                workdir,
                max_slots: req.max_slots.unwrap_or(2),
                mission_token_budget: req.mission_token_budget.unwrap_or(0),
                mission_wall_budget_secs: req.mission_wall_budget_secs.unwrap_or(0),
                advisor_session_id: None,
                provenance: None,
                source_cloud_task_id: None,
                units: vec![EnqueueUnitRequest {
                    unit_id: None,
                    title: req.title,
                    prompt: req.prompt,
                    priority: req.priority.unwrap_or(50),
                    resource_lock: req.resource_lock,
                    vantage: req.vantage,
                    unit_token_budget: req.unit_token_budget.unwrap_or(0),
                    unit_wall_budget_secs: req.unit_wall_budget_secs.unwrap_or(0),
                }],
            })
            .map_err(|e| e.to_string())?;
        let snap = store
            .snapshot(Some(&mission.mission_id), Vec::new())
            .map_err(|e| e.to_string())?;
        let wake_req = MissionControlParams {
            mission_id: mission.mission_id.clone(),
            action: "tick".to_owned(),
            ..MissionControlParams::default()
        };
        let live_snap =
            try_notify_qioqiod_mission_control(&self.db_path, "tick", &wake_req).await;
        Ok(json!({
            "mission": mission,
            "units": units,
            "snapshot": live_snap.or(snap),
        }))
    }

    async fn status(&self, req: MissionStatusParams) -> Result<Value, String> {
        let store = self.open_store()?;
        let snap = store
            .snapshot(req.mission_id.as_deref(), Vec::new())
            .map_err(|e| e.to_string())?;
        let missions = if req.mission_id.is_none() {
            store.list_missions().map_err(|e| e.to_string())?
        } else {
            store
                .get_mission(req.mission_id.as_deref().unwrap_or_default())
                .map_err(|e| e.to_string())?
                .into_iter()
                .collect()
        };
        let events = if req.include_events
            && let Some(mid) = snap
                .as_ref()
                .and_then(|s| s.mission_id.as_deref())
                .or(req.mission_id.as_deref())
        {
            store.list_events(mid, 50).map_err(|e| e.to_string())?
        } else {
            Vec::new()
        };
        Ok(json!({
            "snapshot": snap,
            "missions": missions,
            "events": events,
        }))
    }

    async fn control(&self, req: MissionControlParams) -> Result<Value, String> {
        let action = MissionControlAction::parse(&req.action)
            .ok_or_else(|| format!("unknown mission control action '{}'", req.action))?;
        if let Some(snap) =
            try_notify_qioqiod_mission_control(&self.db_path, &req.action, &req).await
        {
            return Ok(json!({
                "mission_id": req.mission_id.trim(),
                "action": req.action,
                "snapshot": snap,
                "notified_daemon": true,
            }));
        }
        let store = self.open_store()?;
        apply_store_control(&store, action, &req).map_err(|e| e.to_string())
    }
}

pub(crate) fn build_local_mission_client(
    db_path: Option<&Path>,
    default_workdir: &Path,
) -> Arc<dyn MissionControlClient> {
    Arc::new(LocalMissionControlClient::new(
        resolve_missions_db_path(db_path),
        default_workdir.to_path_buf(),
    ))
}

fn apply_store_control(
    store: &MissionQueueStore,
    action: MissionControlAction,
    req: &MissionControlParams,
) -> Result<Value> {
    let mid = req.mission_id.trim();
    if mid.is_empty() {
        bail!("mission_id must not be empty");
    }
    match action {
        MissionControlAction::Pause => {
            if let Some(uid) = req.unit_id.as_deref() {
                let to_status = if req.release_lock {
                    UnitStatus::Suspended
                } else {
                    UnitStatus::Paused
                };
                store.transition_unit(
                    uid,
                    to_status,
                    req.release_lock,
                    "paused",
                    json!({ "release_lock": req.release_lock, "source": "cli_or_tool" }),
                )?;
            } else {
                for u in store.list_units(mid)? {
                    if u.status == UnitStatus::Running {
                        let to_status = if req.release_lock {
                            UnitStatus::Suspended
                        } else {
                            UnitStatus::Paused
                        };
                        let _ = store.transition_unit(
                            &u.unit_id,
                            to_status,
                            req.release_lock,
                            "paused",
                            json!({ "release_lock": req.release_lock, "source": "cli_or_tool" }),
                        )?;
                    }
                }
                store.transition_mission(
                    mid,
                    MissionStatus::Paused,
                    "paused",
                    json!({ "release_lock": req.release_lock }),
                )?;
            }
        }
        MissionControlAction::Resume => {
            if req.additional_tokens.unwrap_or(0) > 0 || req.additional_wall_secs.unwrap_or(0) > 0 {
                let _ = store.extend_budget(
                    mid,
                    req.additional_tokens.unwrap_or(0),
                    req.additional_wall_secs.unwrap_or(0),
                    true,
                )?;
            } else {
                let _ = store.transition_mission(
                    mid,
                    MissionStatus::Running,
                    "resumed",
                    json!({ "source": "cli_or_tool" }),
                )?;
            }
            if let Some(uid) = req.unit_id.as_deref() {
                let _ = store.prepare_unit_for_resume(uid)?;
            } else {
                for u in store.list_units(mid)? {
                    if matches!(u.status, UnitStatus::Paused | UnitStatus::Suspended) {
                        let _ = store.prepare_unit_for_resume(&u.unit_id)?;
                    }
                }
            }
        }
        MissionControlAction::Steer => {
            let msg = req
                .message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("steer requires non-empty message"))?;
            let target_uid = match req.unit_id.as_deref() {
                Some(uid) => uid.to_owned(),
                None => store
                    .list_units(mid)?
                    .into_iter()
                    .find(|u| {
                        matches!(
                            u.status,
                            UnitStatus::Running
                                | UnitStatus::Paused
                                | UnitStatus::Suspended
                                | UnitStatus::Queued
                        )
                    })
                    .map(|u| u.unit_id)
                    .ok_or_else(|| anyhow::anyhow!("no active or queued unit in mission '{mid}'"))?,
            };
            let _ = store.steer_unit(&target_uid, msg)?;
        }
        MissionControlAction::ExtendBudget => {
            let _ = store.extend_budget(
                mid,
                req.additional_tokens.unwrap_or(0),
                req.additional_wall_secs.unwrap_or(0),
                true,
            )?;
        }
        MissionControlAction::Cancel => {
            if let Some(uid) = req.unit_id.as_deref() {
                store.transition_unit(
                    uid,
                    UnitStatus::Cancelled,
                    true,
                    "failed",
                    json!({ "cancelled": true }),
                )?;
                let _ = store.reconcile_mission_completion(mid)?;
            } else {
                for u in store.list_units(mid)? {
                    if matches!(
                        u.status,
                        UnitStatus::Queued
                            | UnitStatus::Running
                            | UnitStatus::Paused
                            | UnitStatus::Suspended
                    ) {
                        let _ = store.transition_unit(
                            &u.unit_id,
                            UnitStatus::Cancelled,
                            true,
                            "failed",
                            json!({ "cancelled": true }),
                        )?;
                    }
                }
                store.transition_mission(
                    mid,
                    MissionStatus::Cancelled,
                    "failed",
                    json!({ "cancelled": true }),
                )?;
            }
        }
        MissionControlAction::Tick => {}
    }
    let snap = store.snapshot(Some(mid), Vec::new())?;
    Ok(json!({
        "mission_id": mid,
        "action": req.action,
        "snapshot": snap,
    }))
}

pub async fn exec_mission(args: MissionArgs) -> Result<Value> {
    let db_path = resolve_missions_db_path(args.db_path.as_deref());
    let store = MissionQueueStore::open(&db_path)?;

    match args.command {
        MissionCommand::Status {
            mission_id,
            include_events,
        } => {
            let snap = store.snapshot(mission_id.as_deref(), Vec::new())?;
            let missions = if let Some(ref mid) = mission_id {
                store.get_mission(mid)?.into_iter().collect()
            } else {
                store.list_missions()?
            };
            let events = if include_events
                && let Some(mid) = snap
                    .as_ref()
                    .and_then(|s| s.mission_id.as_deref())
                    .or(mission_id.as_deref())
            {
                store.list_events(mid, 50)?
            } else {
                Vec::new()
            };
            Ok(json!({
                "db_path": db_path,
                "snapshot": snap,
                "missions": missions,
                "events": events,
            }))
        }
        MissionCommand::Add {
            mission_id,
            title,
            prompt,
            profile,
            workdir,
            max_slots,
            resource_lock,
            vantage,
            priority,
            unit_token_budget,
            unit_wall_budget_secs,
            mission_token_budget,
            mission_wall_budget_secs,
        } => {
            if let Some(mid) = mission_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let unit = store.enqueue_unit(
                    mid,
                    EnqueueUnitRequest {
                        unit_id: None,
                        title,
                        prompt,
                        priority,
                        resource_lock,
                        vantage,
                        unit_token_budget,
                        unit_wall_budget_secs,
                    },
                )?;
                let snap = store.snapshot(Some(mid), Vec::new())?;
                let wake_req = MissionControlParams {
                    mission_id: mid.to_owned(),
                    action: "tick".to_owned(),
                    ..MissionControlParams::default()
                };
                let live_snap =
                    try_notify_qioqiod_mission_control(&db_path, "tick", &wake_req).await;
                return Ok(json!({
                    "mission_id": mid,
                    "unit": unit,
                    "snapshot": live_snap.or(snap),
                }));
            }
            let abs_workdir = std::fs::canonicalize(&workdir).unwrap_or(workdir);
            let (mission, units) = store.enqueue_mission(EnqueueMissionRequest {
                mission_id: None,
                title: title.clone(),
                scenario_profile: profile,
                workdir: abs_workdir.display().to_string(),
                max_slots,
                mission_token_budget,
                mission_wall_budget_secs,
                advisor_session_id: None,
                provenance: None,
                source_cloud_task_id: None,
                units: vec![EnqueueUnitRequest {
                    unit_id: None,
                    title,
                    prompt,
                    priority,
                    resource_lock,
                    vantage,
                    unit_token_budget,
                    unit_wall_budget_secs,
                }],
            })?;
            let snap = store.snapshot(Some(&mission.mission_id), Vec::new())?;
            let wake_req = MissionControlParams {
                mission_id: mission.mission_id.clone(),
                action: "tick".to_owned(),
                ..MissionControlParams::default()
            };
            let live_snap =
                try_notify_qioqiod_mission_control(&db_path, "tick", &wake_req).await;
            Ok(json!({
                "mission": mission,
                "units": units,
                "snapshot": live_snap.or(snap),
            }))
        }
        MissionCommand::Pause {
            mission_id,
            unit_id,
            release_lock,
        } => {
            let params = MissionControlParams {
                mission_id,
                unit_id,
                action: "pause".to_owned(),
                release_lock,
                ..MissionControlParams::default()
            };
            if let Some(snap) =
                try_notify_qioqiod_mission_control(&db_path, "pause", &params).await
            {
                return Ok(json!({
                    "mission_id": params.mission_id.trim(),
                    "action": params.action,
                    "snapshot": snap,
                    "notified_daemon": true,
                }));
            }
            apply_store_control(&store, MissionControlAction::Pause, &params)
        }
        MissionCommand::Resume {
            mission_id,
            unit_id,
            additional_tokens,
            additional_wall_secs,
        } => {
            let has_budget_ext = additional_tokens.unwrap_or(0) > 0
                || additional_wall_secs.unwrap_or(0) > 0;
            let ipc_action = if has_budget_ext {
                "extend_budget"
            } else {
                "resume"
            };
            let params = MissionControlParams {
                mission_id,
                unit_id,
                action: ipc_action.to_owned(),
                additional_tokens,
                additional_wall_secs,
                ..MissionControlParams::default()
            };
            if let Some(snap) =
                try_notify_qioqiod_mission_control(&db_path, ipc_action, &params).await
            {
                return Ok(json!({
                    "mission_id": params.mission_id.trim(),
                    "action": params.action,
                    "snapshot": snap,
                    "notified_daemon": true,
                }));
            }
            apply_store_control(&store, MissionControlAction::Resume, &params)
        }
        MissionCommand::Steer {
            mission_id,
            message,
            unit_id,
        } => {
            let params = MissionControlParams {
                mission_id,
                unit_id,
                action: "steer".to_owned(),
                message: Some(message),
                ..MissionControlParams::default()
            };
            if let Some(snap) =
                try_notify_qioqiod_mission_control(&db_path, "steer", &params).await
            {
                return Ok(json!({
                    "mission_id": params.mission_id.trim(),
                    "action": params.action,
                    "snapshot": snap,
                    "notified_daemon": true,
                }));
            }
            apply_store_control(&store, MissionControlAction::Steer, &params)
        }
    }
}
