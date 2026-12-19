//! Wave 4 Admin-only controlled Web Terminal (PTY) RPC dispatcher & peer cleanup.
//!
//! Security invariants:
//! - Strictly `DeviceRole::Admin` ONLY (`Viewer` & `Operator` receive `forbidden`).
//! - Per-peer terminal ownership (`peer.terminal_ids`) blocks cross-peer injection/resize/close.
//! - Every peer's open terminals are terminated immediately on disconnect, revocation, or shutdown.

use std::sync::Arc;

use super::RemoteHubState;
use super::bridge::{RemoteMuxClientMsg, RemoteMuxServerMsg, RemoteWorkspaceBridge};
use super::mux_dispatch::MuxPeerSession;
use super::pairing::DeviceRole;

const MAX_TERMINALS_PER_PEER: usize = 2;
const MAX_INPUT_BYTES: usize = 16 * 1024;

fn admin_only_err(req_id: String, role: DeviceRole) -> RemoteMuxServerMsg {
    RemoteMuxServerMsg::Error {
        req_id,
        code: "forbidden".to_owned(),
        message: format!(
            "device role '{}' cannot access host terminal; admin role required",
            role.as_str()
        ),
    }
}

pub(super) async fn dispatch_terminal_msg(
    bridge: &Arc<dyn RemoteWorkspaceBridge>,
    peer: &mut MuxPeerSession,
    role: DeviceRole,
    msg: RemoteMuxClientMsg,
) -> Option<Vec<RemoteMuxServerMsg>> {
    match msg {
        RemoteMuxClientMsg::TerminalOpen {
            req_id,
            thread_id,
            cols,
            rows,
        } => {
            if !role.can_admin() {
                return Some(vec![admin_only_err(req_id, role)]);
            }
            if peer.terminal_ids.len() >= MAX_TERMINALS_PER_PEER {
                return Some(vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "limit_exceeded".to_owned(),
                    message: format!(
                        "maximum {MAX_TERMINALS_PER_PEER} concurrent terminals per remote peer"
                    ),
                }]);
            }
            let safe_cols = cols.clamp(20, 300);
            let safe_rows = rows.clamp(6, 120);
            Some(
                match bridge.terminal_open(&thread_id, safe_cols, safe_rows).await {
                    Ok((terminal_id, cwd, shell)) => {
                        peer.terminal_ids.insert(terminal_id.clone());
                        vec![RemoteMuxServerMsg::TerminalOpened {
                            req_id,
                            terminal_id,
                            thread_id,
                            cwd,
                            shell,
                        }]
                    }
                    Err(err) => vec![RemoteMuxServerMsg::Error {
                        req_id,
                        code: "terminal_open_failed".to_owned(),
                        message: err.to_string(),
                    }],
                },
            )
        }
        RemoteMuxClientMsg::TerminalInput {
            req_id,
            terminal_id,
            data,
        } => {
            if !role.can_admin() {
                return Some(vec![admin_only_err(req_id, role)]);
            }
            if !peer.terminal_ids.contains(&terminal_id) {
                return Some(vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "forbidden".to_owned(),
                    message: "terminal does not belong to this peer session".to_owned(),
                }]);
            }
            if data.len() > MAX_INPUT_BYTES {
                return Some(vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "payload_too_large".to_owned(),
                    message: "terminal input chunk exceeds limit".to_owned(),
                }]);
            }
            Some(match bridge.terminal_input(&terminal_id, &data).await {
                Ok(()) => Vec::new(),
                Err(err) => vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "terminal_input_failed".to_owned(),
                    message: err.to_string(),
                }],
            })
        }
        RemoteMuxClientMsg::TerminalResize {
            req_id,
            terminal_id,
            cols,
            rows,
        } => {
            if !role.can_admin() {
                return Some(vec![admin_only_err(req_id, role)]);
            }
            if !peer.terminal_ids.contains(&terminal_id) {
                return Some(vec![RemoteMuxServerMsg::Error {
                    req_id,
                    code: "forbidden".to_owned(),
                    message: "terminal does not belong to this peer session".to_owned(),
                }]);
            }
            let safe_cols = cols.clamp(20, 300);
            let safe_rows = rows.clamp(6, 120);
            Some(
                match bridge
                    .terminal_resize(&terminal_id, safe_cols, safe_rows)
                    .await
                {
                    Ok(()) => vec![RemoteMuxServerMsg::Ack { req_id, ok: true }],
                    Err(err) => vec![RemoteMuxServerMsg::Error {
                        req_id,
                        code: "terminal_resize_failed".to_owned(),
                        message: err.to_string(),
                    }],
                },
            )
        }
        RemoteMuxClientMsg::TerminalClose {
            req_id,
            terminal_id,
        } => {
            if !role.can_admin() {
                return Some(vec![admin_only_err(req_id, role)]);
            }
            if !peer.terminal_ids.remove(&terminal_id) {
                return Some(vec![RemoteMuxServerMsg::Ack { req_id, ok: true }]);
            }
            let _ = bridge.terminal_close(&terminal_id).await;
            Some(vec![RemoteMuxServerMsg::Ack { req_id, ok: true }])
        }
        _ => None,
    }
}

/// Immediately kills every host PTY owned by `peer` (called on disconnect, kick, or shutdown).
pub(super) async fn cleanup_peer_terminals(state: &Arc<RemoteHubState>, peer: &mut MuxPeerSession) {
    if peer.terminal_ids.is_empty() {
        return;
    }
    let ids: Vec<String> = peer.terminal_ids.drain().collect();
    if let Some(bridge) = state.workspace_bridge() {
        for tid in ids {
            let _ = bridge.terminal_close(&tid).await;
        }
    }
}
