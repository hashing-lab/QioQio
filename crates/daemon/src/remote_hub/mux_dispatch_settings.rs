//! Wave 3 Schedules & Settings Center RPC dispatcher (strict Admin-only mutations).

use std::sync::Arc;

use crate::error::DaemonError;

use super::RemoteHubState;
use super::bridge::{RemoteMuxClientMsg, RemoteMuxServerMsg, RemoteWorkspaceBridge};
use super::bridge_settings::RemoteDeviceAdminAction;
use super::pairing::DeviceRole;

fn admin_required(req_id: String, role: DeviceRole, action: &str) -> RemoteMuxServerMsg {
    RemoteMuxServerMsg::Error {
        req_id,
        code: "forbidden".to_owned(),
        message: format!(
            "device role '{}' cannot perform {action}; admin role required",
            role.as_str()
        ),
    }
}

fn map_err_code(err: &DaemonError, fallback: &str) -> String {
    match err {
        DaemonError::Unauthorized(_) => "unauthorized".to_owned(),
        DaemonError::InvalidTarget(_) => "invalid_target".to_owned(),
        _ => fallback.to_owned(),
    }
}

pub(super) async fn dispatch_settings_msg(
    state: &Arc<RemoteHubState>,
    bridge: &Arc<dyn RemoteWorkspaceBridge>,
    role: DeviceRole,
    msg: RemoteMuxClientMsg,
) -> Option<Vec<RemoteMuxServerMsg>> {
    match msg {
        RemoteMuxClientMsg::ListSchedules { req_id } => {
            let (schedules, recent_runs) = bridge.list_schedules().await;
            Some(vec![RemoteMuxServerMsg::SchedulesSnapshot {
                req_id,
                schedules,
                recent_runs,
            }])
        }
        RemoteMuxClientMsg::UpsertSchedule { req_id, schedule } => {
            if !role.can_admin() {
                return Some(vec![admin_required(req_id, role, "creating or editing schedules")]);
            }
            Some(match bridge.upsert_schedule(schedule).await {
                Ok((schedules, recent_runs)) => vec![RemoteMuxServerMsg::SchedulesSnapshot {
                    req_id,
                    schedules,
                    recent_runs,
                }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: map_err_code(&err, "upsert_schedule_failed"),
                    message: err.to_string(),
                }],
            })
        }
        RemoteMuxClientMsg::ScheduleAction {
            req_id,
            schedule_id,
            action,
        } => {
            if !role.can_admin() {
                return Some(vec![admin_required(req_id, role, "modifying or running schedules")]);
            }
            Some(match bridge.schedule_action(&schedule_id, action).await {
                Ok((schedules, recent_runs)) => vec![RemoteMuxServerMsg::SchedulesSnapshot {
                    req_id,
                    schedules,
                    recent_runs,
                }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: map_err_code(&err, "schedule_action_failed"),
                    message: err.to_string(),
                }],
            })
        }
        RemoteMuxClientMsg::GetSettingsOverview { req_id } => {
            let mut overview = bridge.get_settings_overview().await;
            overview.paired_devices = state.pairing.list_devices();
            overview.pending_pairings = state.pairing.list_pending_pairings();
            Some(vec![RemoteMuxServerMsg::SettingsOverview {
                req_id,
                overview,
            }])
        }
        RemoteMuxClientMsg::ToggleModule {
            req_id,
            module_id,
            scope,
            project_id,
            thread_id,
        } => {
            if !role.can_admin() {
                return Some(vec![admin_required(req_id, role, "toggling host modules")]);
            }
            Some(
                match bridge
                    .toggle_module(&module_id, scope, project_id, thread_id)
                    .await
                {
                    Ok(mut overview) => {
                        overview.paired_devices = state.pairing.list_devices();
                        overview.pending_pairings = state.pairing.list_pending_pairings();
                        vec![RemoteMuxServerMsg::SettingsOverview { req_id, overview }]
                    }
                    Err(err) => vec![RemoteMuxServerMsg::Error {
                        req_id,
                        code: map_err_code(&err, "toggle_module_failed"),
                        message: err.to_string(),
                    }],
                },
            )
        }
        RemoteMuxClientMsg::ManagePairedDevice {
            req_id,
            action,
            target_id,
            role: grant_role,
        } => {
            if !role.can_admin() {
                return Some(vec![admin_required(req_id, role, "managing paired devices")]);
            }
            let result = match action {
                RemoteDeviceAdminAction::ApprovePairing => state
                    .pairing
                    .approve_pairing(&target_id, grant_role.unwrap_or(DeviceRole::Operator))
                    .map(|_| ()),
                RemoteDeviceAdminAction::RejectPairing => {
                    if state.pairing.reject_pairing(&target_id) {
                        Ok(())
                    } else {
                        Err(DaemonError::InvalidTarget(format!(
                            "pairing '{target_id}' not found"
                        )))
                    }
                }
                RemoteDeviceAdminAction::RevokeDevice => {
                    if state.revoke_device(&target_id) {
                        Ok(())
                    } else {
                        Err(DaemonError::InvalidTarget(format!(
                            "device '{target_id}' not found"
                        )))
                    }
                }
            };
            Some(match result {
                Ok(()) => {
                    let mut overview = bridge.get_settings_overview().await;
                    overview.paired_devices = state.pairing.list_devices();
                    overview.pending_pairings = state.pairing.list_pending_pairings();
                    vec![RemoteMuxServerMsg::SettingsOverview { req_id, overview }]
                }
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: map_err_code(&err, "manage_device_failed"),
                    message: err.to_string(),
                }],
            })
        }
        _ => None,
    }
}
