//! Wave 2 Right-Dock RPC dispatcher (files, Git with Admin-gated commits/branches,
//! M04 blackboard, tasks/milestones, and `events.jsonl` session tree).

use std::sync::Arc;

use crate::error::DaemonError;

use super::bridge::{RemoteMuxClientMsg, RemoteMuxServerMsg, RemoteWorkspaceBridge};
use super::pairing::DeviceRole;

fn role_err(req_id: String, role: DeviceRole, action: &str, admin_only: bool) -> RemoteMuxServerMsg {
    let required = if admin_only {
        "admin role"
    } else {
        "operator or admin role"
    };
    RemoteMuxServerMsg::Error {
        req_id,
        code: "forbidden".to_owned(),
        message: format!(
            "device role '{}' cannot perform {action}; {required} required",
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

pub(super) async fn dispatch_dock_msg(
    bridge: &Arc<dyn RemoteWorkspaceBridge>,
    role: DeviceRole,
    msg: RemoteMuxClientMsg,
) -> Option<Vec<RemoteMuxServerMsg>> {
    match msg {
        RemoteMuxClientMsg::ListThreadFiles {
            req_id,
            thread_id,
            rel_dir,
        } => Some(match bridge.list_thread_files(&thread_id, rel_dir).await {
            Ok((current_dir, entries)) => vec![RemoteMuxServerMsg::ThreadFiles {
                req_id,
                thread_id,
                current_dir,
                entries,
            }],
            Err(err) => vec![RemoteMuxServerMsg::Error {
                req_id,
                code: map_err_code(&err, "list_thread_files_failed"),
                message: err.to_string(),
            }],
        }),
        RemoteMuxClientMsg::ReadThreadFile {
            req_id,
            thread_id,
            rel_path,
        } => Some(match bridge.read_thread_file(&thread_id, &rel_path).await {
            Ok(file) => vec![RemoteMuxServerMsg::ThreadFileContent {
                req_id,
                thread_id,
                file,
            }],
            Err(err) => vec![RemoteMuxServerMsg::Error {
                req_id,
                code: map_err_code(&err, "read_thread_file_failed"),
                message: err.to_string(),
            }],
        }),
        RemoteMuxClientMsg::GetThreadGitStatus { req_id, thread_id } => Some(
            match bridge.get_thread_git_status(&thread_id).await {
                Ok(status) => vec![RemoteMuxServerMsg::ThreadGitStatus {
                    req_id,
                    thread_id,
                    status,
                }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: map_err_code(&err, "git_status_failed"),
                    message: err.to_string(),
                }],
            },
        ),
        RemoteMuxClientMsg::GitThreadAction {
            req_id,
            thread_id,
            action,
            path,
            message,
            branch,
            stage_all_if_none,
        } => {
            if action.requires_admin() {
                if !role.can_admin() {
                    return Some(vec![role_err(req_id, role, "git commit or branch mutation", true)]);
                }
            } else if !role.can_interact() {
                return Some(vec![role_err(req_id, role, "git staging", false)]);
            }
            Some(
                match bridge
                    .git_thread_action(&thread_id, action, path, message, branch, stage_all_if_none)
                    .await
                {
                    Ok(status) => {
                        let mut out = vec![RemoteMuxServerMsg::ThreadGitStatus {
                            req_id,
                            thread_id: thread_id.clone(),
                            status,
                        }];
                        if let Some(snapshot) = bridge.get_thread_snapshot(&thread_id).await {
                            out.push(RemoteMuxServerMsg::ThreadSnapshot {
                                req_id: String::new(),
                                snapshot,
                            });
                        }
                        out
                    }
                    Err(err) => vec![RemoteMuxServerMsg::Error {
                        req_id,
                        code: map_err_code(&err, "git_action_failed"),
                        message: err.to_string(),
                    }],
                },
            )
        }
        RemoteMuxClientMsg::GetThreadBlackboard { req_id, thread_id } => Some(
            match bridge.get_thread_blackboard(&thread_id).await {
                Ok(entries) => vec![RemoteMuxServerMsg::ThreadBlackboard {
                    req_id,
                    thread_id,
                    entries,
                }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: map_err_code(&err, "blackboard_failed"),
                    message: err.to_string(),
                }],
            },
        ),
        RemoteMuxClientMsg::GetThreadTasks { req_id, thread_id } => Some(
            match bridge.get_thread_tasks(&thread_id).await {
                Ok((tasks, milestones)) => vec![RemoteMuxServerMsg::ThreadTasks {
                    req_id,
                    thread_id,
                    tasks,
                    milestones,
                }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: map_err_code(&err, "tasks_failed"),
                    message: err.to_string(),
                }],
            },
        ),
        RemoteMuxClientMsg::MutateThreadTask {
            req_id,
            thread_id,
            action,
            item_id,
            title,
        } => {
            if !role.can_interact() {
                return Some(vec![role_err(req_id, role, "mutating thread tasks", false)]);
            }
            Some(
                match bridge
                    .mutate_thread_task(&thread_id, action, item_id, title)
                    .await
                {
                    Ok((tasks, milestones)) => vec![RemoteMuxServerMsg::ThreadTasks {
                        req_id,
                        thread_id,
                        tasks,
                        milestones,
                    }],
                    Err(err) => vec![RemoteMuxServerMsg::Error {
                        req_id,
                        code: map_err_code(&err, "mutate_task_failed"),
                        message: err.to_string(),
                    }],
                },
            )
        }
        RemoteMuxClientMsg::GetThreadSessionTree { req_id, thread_id } => Some(
            match bridge.get_thread_session_tree(&thread_id).await {
                Ok(events) => vec![RemoteMuxServerMsg::ThreadSessionTree {
                    req_id,
                    thread_id,
                    events,
                }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: map_err_code(&err, "session_tree_failed"),
                    message: err.to_string(),
                }],
            },
        ),
        RemoteMuxClientMsg::RewindSessionEvent {
            req_id,
            thread_id,
            event_id,
        } => {
            if !role.can_interact() {
                return Some(vec![role_err(req_id, role, "rewinding session event tree", false)]);
            }
            Some(match bridge.rewind_session_event(&thread_id, &event_id).await {
                Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: map_err_code(&err, "rewind_session_event_failed"),
                    message: err.to_string(),
                }],
            })
        }
        _ => None,
    }
}
