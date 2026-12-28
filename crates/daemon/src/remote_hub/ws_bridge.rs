//! Browser WebSocket upgrade handling, direct mux v2 WebSocket bridge, and RBAC frame adapters.

use std::sync::Arc;

use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::error::{DaemonError, DaemonResult};
use crate::protocol::{
    ClientFrame, MAX_FRAME_BYTES, OutboundRedactor, ServerFrame, decode_client_frame,
    encode_client_frame, encode_server_frame_inline,
};
use crate::remote_ipc::connect_raw_ipc;
use crate::server::{FrameReader, FrameWriter, serve_frame_session};

use super::bridge::{
    RemoteBridgeEvent, RemoteMuxClientMsg, RemoteMuxServerMsg, encode_redacted_mux_msg,
};
use super::http_routes::extract_query_param;
use super::mux_dispatch;
use super::pairing::{DeviceRole, RemotePairingStore};
use super::{HubSessionTarget, RemoteHubState};

fn ws_err_resp(status: StatusCode, msg: &str) -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(Some(msg.to_owned()))
        .unwrap_or_else(|_| {
            tokio_tungstenite::tungstenite::http::Response::new(Some(msg.to_owned()))
        })
}

#[allow(clippy::result_large_err)]
pub(super) async fn handle_browser_ws(
    state: Arc<RemoteHubState>,
    stream: TcpStream,
    _first_line: &str,
) -> DaemonResult<()> {
    let state_cb = Arc::clone(&state);
    let mut auth_info: Option<(String, DeviceRole, String)> = None;
    let auth_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let auth_slot_cb = Arc::clone(&auth_slot);

    let ws_stream = accept_hdr_async(stream, move |req: &Request, resp: Response| {
        let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok());
        if !state_cb.is_origin_allowed(origin, host) {
            return Err(ws_err_resp(StatusCode::FORBIDDEN, "origin not allowed"));
        }

        let uri = req.uri();
        let path = uri.path();
        let query = uri.query().unwrap_or("");
        let session_id = if path == "/api/remote/v2/ws" {
            "__mux_v2__".to_owned()
        } else {
            let Some(rest) = path.strip_prefix("/api/remote/sessions/") else {
                return Err(ws_err_resp(StatusCode::NOT_FOUND, "unknown websocket path"));
            };
            let Some(sid) = rest.strip_suffix("/ws") else {
                return Err(ws_err_resp(StatusCode::NOT_FOUND, "unknown websocket path"));
            };
            if sid.is_empty() || sid.contains('/') {
                return Err(ws_err_resp(StatusCode::BAD_REQUEST, "invalid session id"));
            }
            sid.to_owned()
        };

        let Some(ticket) = extract_query_param(query, "ticket") else {
            return Err(ws_err_resp(StatusCode::UNAUTHORIZED, "missing ws ticket"));
        };
        let Some((device_id, role)) = state_cb.pairing.consume_ws_ticket(&ticket) else {
            return Err(ws_err_resp(
                StatusCode::UNAUTHORIZED,
                "invalid, expired, or already-used ws ticket",
            ));
        };
        if let Ok(mut guard) = auth_slot_cb.lock() {
            *guard = Some((device_id, role, session_id));
        }
        Ok(resp)
    })
    .await
    .map_err(|e| DaemonError::Unauthorized(format!("remote hub WS handshake rejected: {e}")))?;

    if let Ok(mut guard) = auth_slot.lock() {
        auth_info = guard.take();
    }
    let Some((device_id, role, session_id)) = auth_info else {
        return Err(DaemonError::Unauthorized("missing ws auth context".to_owned()));
    };

    if session_id == "__mux_v2__" {
        return handle_direct_mux_v2_ws(state, ws_stream, device_id, role).await;
    }

    let Some(target) = state.resolve_session_target(&session_id).await else {
        let (mut sink, _) = ws_stream.split();
        let err_frame = encode_server_frame_inline(
            &ServerFrame::Error {
                code: "session_not_found".to_owned(),
                message: format!("session '{session_id}' not found"),
            },
            state.redactor.as_ref(),
        )?;
        let _ = sink.send(Message::Text(err_frame.into())).await;
        let _ = sink.close().await;
        return Ok(());
    };

    let mut revoke_rx = state.revoke_tx.subscribe();
    let pairing = Arc::clone(&state.pairing);
    let dev_id_check = device_id.clone();

    match target {
        HubSessionTarget::InProcess(host) => {
            let (sink, stream) = ws_stream.split();
            let shared_sink = Arc::new(tokio::sync::Mutex::new(sink));
            let reader = RbacWsFrameReader {
                stream,
                sink: Arc::clone(&shared_sink),
                redactor: Arc::clone(&state.redactor),
                role,
                revoke_rx: revoke_rx.clone(),
                pairing,
                device_id: dev_id_check,
            };
            let writer = RbacWsFrameWriter { sink: shared_sink };
            serve_frame_session(host, reader, writer).await
        }
        HubSessionTarget::ExternalIpc(endpoint) => {
            let ipc = connect_raw_ipc(&endpoint).await?;
            let (ipc_rd, mut ipc_wr) = tokio::io::split(ipc);
            let mut ipc_lines = BufReader::new(ipc_rd).lines();
            let (mut ws_sink, mut ws_stream) = ws_stream.split();
            let redactor = Arc::clone(&state.redactor);

            loop {
                tokio::select! {
                    changed = revoke_rx.changed() => {
                        if changed.is_err() || !is_device_still_active(&pairing, &dev_id_check) {
                            let _ = ws_sink.close().await;
                            break;
                        }
                    }
                    maybe_line = ipc_lines.next_line() => {
                        match maybe_line {
                            Ok(Some(line)) => {
                                let scrubbed = redactor.redact_text(&line);
                                if ws_sink.send(Message::Text(scrubbed.into())).await.is_err() {
                                    break;
                                }
                            }
                            _ => break,
                        }
                    }
                    maybe_msg = ws_stream.next() => {
                        match maybe_msg {
                            Some(Ok(Message::Text(text))) => {
                                let Ok(frame) = decode_client_frame(text.as_str()) else {
                                    continue;
                                };
                                if let Err(reason) = enforce_client_frame_rbac(&frame, role) {
                                    let err = encode_server_frame_inline(
                                        &ServerFrame::Error {
                                            code: "forbidden".to_owned(),
                                            message: reason,
                                        },
                                        redactor.as_ref(),
                                    )?;
                                    let _ = ws_sink.send(Message::Text(err.into())).await;
                                    continue;
                                }
                                let encoded = encode_client_frame(&frame)?;
                                if ipc_wr.write_all(encoded.as_bytes()).await.is_err()
                                    || ipc_wr.flush().await.is_err()
                                {
                                    break;
                                }
                            }
                            Some(Ok(Message::Close(_))) | None => break,
                            _ => {}
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

fn is_device_still_active(pairing: &RemotePairingStore, device_id: &str) -> bool {
    pairing
        .list_devices()
        .iter()
        .any(|d| d.device_id == device_id && !d.revoked)
}

async fn handle_direct_mux_v2_ws(
    state: Arc<RemoteHubState>,
    ws_stream: tokio_tungstenite::WebSocketStream<TcpStream>,
    device_id: String,
    role: DeviceRole,
) -> DaemonResult<()> {
    let (mut sink, mut stream) = ws_stream.split();
    let mut peer = mux_dispatch::MuxPeerSession::authenticated(device_id.clone(), role);
    let mut revoke_rx = state.revoke_tx.subscribe();
    let mut shutdown_rx = state.shutdown_tx.subscribe();
    let mut bridge_rx = state.workspace_bridge().map(|b| b.subscribe_events());

    let auth_ok = RemoteMuxServerMsg::AuthOk {
        device_id: device_id.clone(),
        role,
        host_name: mux_dispatch::host_display_name(),
    };
    if let Ok(json) = encode_redacted_mux_msg(&auth_ok, state.redactor.as_ref()) {
        let _ = sink.send(Message::Text(json.into())).await;
    }

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = sink.close().await;
                    break;
                }
            }
            changed = revoke_rx.changed() => {
                if changed.is_err() || !is_device_still_active(&state.pairing, &device_id) {
                    let _ = sink.close().await;
                    break;
                }
            }
            ev = async {
                match bridge_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(bridge) = state.workspace_bridge() else { continue };
                match ev {
                    Ok(RemoteBridgeEvent::ThreadsListChanged)
                    | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let threads = bridge.list_threads().await;
                        let msg = RemoteMuxServerMsg::Threads {
                            req_id: String::new(),
                            threads,
                        };
                        if let Ok(json) = encode_redacted_mux_msg(&msg, state.redactor.as_ref())
                            && sink.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Ok(RemoteBridgeEvent::ThreadUpdated {
                        thread_id,
                        revision: _,
                        has_pending_approval,
                    }) => {
                        if peer.subscribed_thread_id.as_deref() == Some(thread_id.as_str())
                            && let Some(snapshot) = bridge.get_thread_snapshot(&thread_id).await
                        {
                            let msg = RemoteMuxServerMsg::ThreadSnapshot {
                                req_id: String::new(),
                                snapshot,
                            };
                            if let Ok(json) = encode_redacted_mux_msg(&msg, state.redactor.as_ref())
                                && sink.send(Message::Text(json.into())).await.is_err()
                            {
                                break;
                            }
                        }
                        let threads = bridge.list_threads().await;
                        let list_msg = RemoteMuxServerMsg::Threads {
                            req_id: String::new(),
                            threads,
                        };
                        if let Ok(json) = encode_redacted_mux_msg(&list_msg, state.redactor.as_ref())
                            && sink.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                        if has_pending_approval {
                            let notice = RemoteMuxServerMsg::Notice {
                                kind: "approval_needed".to_owned(),
                                message: "Pending approval on host thread".to_owned(),
                                thread_id: Some(thread_id),
                            };
                            if let Ok(json) = encode_redacted_mux_msg(&notice, state.redactor.as_ref()) {
                                let _ = sink.send(Message::Text(json.into())).await;
                            }
                        }
                    }
                    Ok(RemoteBridgeEvent::TerminalOutput { terminal_id, data }) => {
                        if peer.terminal_ids.contains(&terminal_id) {
                            let msg = RemoteMuxServerMsg::TerminalOutput { terminal_id, data };
                            if let Ok(json) = encode_redacted_mux_msg(&msg, state.redactor.as_ref())
                                && sink.send(Message::Text(json.into())).await.is_err()
                            {
                                break;
                            }
                        }
                    }
                    Ok(RemoteBridgeEvent::TerminalExited {
                        terminal_id,
                        exit_code,
                        reason,
                    }) => {
                        if peer.terminal_ids.remove(&terminal_id) {
                            let msg = RemoteMuxServerMsg::TerminalExited {
                                terminal_id,
                                exit_code,
                                reason,
                            };
                            if let Ok(json) = encode_redacted_mux_msg(&msg, state.redactor.as_ref())
                                && sink.send(Message::Text(json.into())).await.is_err()
                            {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        bridge_rx = None;
                    }
                }
            }
            maybe_msg = stream.next() => {
                match maybe_msg {
                    Some(Ok(Message::Text(text))) => {
                        if text.len() > MAX_FRAME_BYTES {
                            break;
                        }
                        let Ok(client_msg) = serde_json::from_str::<RemoteMuxClientMsg>(text.as_str()) else {
                            continue;
                        };
                        // Refresh live role in case Desktop changed it mid-session.
                        if let Some(dev) = state.pairing.list_devices().into_iter().find(|d| d.device_id == device_id) {
                            peer.role = Some(dev.role);
                        }
                        let responses = mux_dispatch::dispatch_mux_message(&state, &mut peer, client_msg).await;
                        for resp in &responses {
                            if let Ok(json) = encode_redacted_mux_msg(resp, state.redactor.as_ref())
                                && sink.send(Message::Text(json.into())).await.is_err()
                            {
                                break;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = sink.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
    super::mux_dispatch_terminal::cleanup_peer_terminals(&state, &mut peer).await;
    Ok(())
}

fn enforce_client_frame_rbac(frame: &ClientFrame, role: DeviceRole) -> Result<(), String> {
    match frame {
        ClientFrame::Hello { .. } | ClientFrame::Detach | ClientFrame::Ping { .. } => Ok(()),
        ClientFrame::FollowUp { .. }
        | ClientFrame::Steer { .. }
        | ClientFrame::HitlDecision { .. }
        | ClientFrame::CancelCurrentTurn { .. }
        | ClientFrame::Rewind { .. }
        | ClientFrame::Compact { .. }
        | ClientFrame::Pause { .. }
        | ClientFrame::Resume
        | ClientFrame::ReloadMcp
        | ClientFrame::MissionControl { .. } => {
            if role.can_interact() {
                Ok(())
            } else {
                Err(format!(
                    "device role '{}' is read-only; mutation frames require operator or admin role",
                    role.as_str()
                ))
            }
        }
        ClientFrame::ShutdownDaemon => {
            if role.can_admin() {
                Ok(())
            } else {
                Err(format!(
                    "device role '{}' cannot shut down daemon (admin role required)",
                    role.as_str()
                ))
            }
        }
    }
}

type SharedWsSink =
    Arc<tokio::sync::Mutex<futures::stream::SplitSink<tokio_tungstenite::WebSocketStream<TcpStream>, Message>>>;

struct RbacWsFrameReader {
    stream: futures::stream::SplitStream<tokio_tungstenite::WebSocketStream<TcpStream>>,
    sink: SharedWsSink,
    redactor: Arc<dyn OutboundRedactor>,
    role: DeviceRole,
    revoke_rx: watch::Receiver<u64>,
    pairing: Arc<RemotePairingStore>,
    device_id: String,
}

#[async_trait::async_trait]
impl FrameReader for RbacWsFrameReader {
    async fn recv_frame(&mut self) -> DaemonResult<Option<ClientFrame>> {
        loop {
            tokio::select! {
                changed = self.revoke_rx.changed() => {
                    if changed.is_err() || !is_device_still_active(&self.pairing, &self.device_id) {
                        let _ = self.sink.lock().await.close().await;
                        return Ok(None);
                    }
                }
                item = self.stream.next() => {
                    let Some(res) = item else { return Ok(None) };
                    let msg = res.map_err(|e| DaemonError::Protocol(format!("remote hub ws read: {e}")))?;
                    match msg {
                        Message::Text(text) => {
                            if text.len() > MAX_FRAME_BYTES {
                                return Err(DaemonError::Protocol("frame exceeds max size".to_owned()));
                            }
                            let frame = decode_client_frame(text.as_str())?;
                            if let Err(reason) = enforce_client_frame_rbac(&frame, self.role) {
                                let err_frame = ServerFrame::Error {
                                    code: "forbidden".to_owned(),
                                    message: reason,
                                };
                                let err_json = encode_server_frame_inline(&err_frame, self.redactor.as_ref())?;
                                let _ = self.sink.lock().await.send(Message::Text(err_json.into())).await;
                                continue;
                            }
                            return Ok(Some(frame));
                        }
                        Message::Close(_) => return Ok(None),
                        Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                        Message::Binary(_) => {
                            return Err(DaemonError::Protocol("binary frames unsupported".to_owned()));
                        }
                    }
                }
            }
        }
    }
}

struct RbacWsFrameWriter {
    sink: SharedWsSink,
}

#[async_trait::async_trait]
impl FrameWriter for RbacWsFrameWriter {
    async fn send_frame(
        &mut self,
        frame: &ServerFrame,
        redactor: &dyn OutboundRedactor,
    ) -> DaemonResult<()> {
        let json = encode_server_frame_inline(frame, redactor)?;
        self.sink
            .lock()
            .await
            .send(Message::Text(json.into()))
            .await
            .map_err(|e| DaemonError::Protocol(format!("remote hub ws write: {e}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::enforce_client_frame_rbac;
    use crate::protocol::ClientFrame;
    use crate::remote_hub::pairing::DeviceRole;

    #[test]
    fn rbac_enforces_interact_role_on_pause_resume_and_mission_control() {
        let frames = [
            ClientFrame::Pause { release_lock: false },
            ClientFrame::Pause { release_lock: true },
            ClientFrame::Resume,
            ClientFrame::MissionControl {
                mission_id: "m1".to_owned(),
                unit_id: None,
                action: "pause".to_owned(),
                release_lock: false,
                message: None,
                additional_tokens: None,
                additional_wall_secs: None,
            },
        ];
        for frame in &frames {
            assert!(
                enforce_client_frame_rbac(frame, DeviceRole::Viewer).is_err(),
                "viewer must not mutate via {frame:?}"
            );
            assert!(
                enforce_client_frame_rbac(frame, DeviceRole::Operator).is_ok(),
                "operator should be allowed for {frame:?}"
            );
            assert!(
                enforce_client_frame_rbac(frame, DeviceRole::Admin).is_ok(),
                "admin should be allowed for {frame:?}"
            );
        }
    }
}
