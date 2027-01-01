//! Outbound E2EE Relay v2 Host Connector (`qioqiod` / `qioqio-desktop` -> `qioqio-relay`).
//!
//! Connects outbound over `ws://` or `wss://` to `/relay/v2/<host_id>?role=host&host_secret=...`,
//! maintains independent per-`peer_id` X25519+PSK AES-256-GCM channels, dispatches decrypted
//! [`RemoteMuxClientMsg`] frames through [`dispatch_mux_message`], pushes live thread updates,
//! and enforces instant device revocation (including Relay-level `Kick`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::protocol::Message;

use crate::e2ee::{E2eeChannel, E2eeEnvelope, E2eeKeypair, E2eeRole, decode_hex_32};
use crate::error::DaemonResult;
use crate::relay::RelayV2Wire;
use crate::relay_transport::{connect_ws_auto_tls, normalize_relay_http_base, normalize_relay_ws_base};
use crate::turn_creds::IceServerConfig;

use super::RemoteHubState;
use super::bridge::{
    RemoteBridgeEvent, RemoteMuxClientMsg, RemoteMuxServerMsg, encode_redacted_mux_msg,
};
use super::mux_dispatch::{MuxPeerSession, dispatch_mux_message};
use super::webrtc_peer::{HostRtcEvent, HostRtcPeer};

/// Outbound connection configuration for the host-side Relay v2 bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayHostConfig {
    /// Base URL of the Relay server (`https://relay.example.com` or `ws://127.0.0.1:9443`).
    pub relay_url: String,
    /// Stable public room identifier for this host (e.g. `host-a1b2c3d4e5f6`).
    pub host_id: String,
    /// Persistent host secret proving ownership of `host_id` to the Relay (never shared with clients).
    pub host_secret: String,
}

impl RelayHostConfig {
    /// Builds the public HTTPS/HTTP base URL for QR pairing links (`#fragment` carries secrets).
    pub fn public_http_base(&self) -> DaemonResult<String> {
        normalize_relay_http_base(&self.relay_url)
    }

    /// Builds the QR pairing URL putting all sensitive pairing parameters in `#fragment` so they
    /// are NEVER transmitted in HTTP requests or logged by the Relay server.
    pub fn build_qr_pairing_url(&self, pair_id: &str, bootstrap_secret: &str) -> DaemonResult<String> {
        let base = self.public_http_base()?;
        Ok(format!(
            "{base}/#v=2&h={}&p={pair_id}&bs={bootstrap_secret}",
            self.host_id
        ))
    }

    fn ws_connect_url(&self) -> DaemonResult<String> {
        let ws_base = normalize_relay_ws_base(&self.relay_url)?;
        Ok(format!(
            "{ws_base}/relay/v2/{}?role=host&host_secret={}",
            self.host_id, self.host_secret
        ))
    }
}

/// Live connection state of the outbound Relay v2 Host Connector.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RelayConnectionStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected {
        relay_url: String,
        host_id: String,
        online_peers: usize,
    },
    Reconnecting {
        attempt: u32,
        last_error: String,
    },
    Error {
        message: String,
    },
}

/// Cleartext handshake messages exchanged ONLY before AES-256-GCM keys are active.
/// Never carries `bootstrap_secret`, `device_token`, or workspace content.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "e2ee_handshake", rename_all = "snake_case")]
pub enum RelayHandshakeMsg {
    /// Client -> Host: initiate ephemeral X25519 key agreement bound to either a pairing
    /// challenge's `bootstrap_secret` (mode = `"pair"`) or a paired device's `SHA-256(device_token)`
    /// (mode = `"device"`).
    ClientHello {
        mode: String,
        client_pub_b64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pair_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_id: Option<String>,
    },
    /// Host -> Client: return host ephemeral X25519 public key (channel is active immediately after).
    HostHello {
        host_pub_b64: String,
        mode: String,
    },
    /// Host -> Client: handshake rejected (unknown/expired pair_id or revoked device_id).
    Reject {
        code: String,
        message: String,
    },
}

struct PeerContext {
    channel: Option<E2eeChannel>,
    session: MuxPeerSession,
    ice_servers: Vec<IceServerConfig>,
    rtc: Option<HostRtcPeer>,
}

/// Handle controlling a background outbound [`RelayHostRunner`].
pub struct RelayHostHandle {
    pub config: RelayHostConfig,
    status_rx: watch::Receiver<RelayConnectionStatus>,
    stop_tx: watch::Sender<bool>,
}

impl RelayHostHandle {
    #[must_use]
    pub fn status(&self) -> RelayConnectionStatus {
        self.status_rx.borrow().clone()
    }

    #[must_use]
    pub fn subscribe_status(&self) -> watch::Receiver<RelayConnectionStatus> {
        self.status_rx.clone()
    }

    pub fn stop(&self) {
        let _ = self.stop_tx.send(true);
    }
}

/// Spawns the outbound E2EE Relay v2 Host Connector with exponential backoff reconnection.
pub fn spawn_relay_host_connector(
    state: Arc<RemoteHubState>,
    config: RelayHostConfig,
) -> DaemonResult<RelayHostHandle> {
    // Validate URL eagerly so UI/CLI gets immediate feedback on typos.
    let _ = config.ws_connect_url()?;
    let (status_tx, status_rx) = watch::channel(RelayConnectionStatus::Connecting);
    let (stop_tx, stop_rx) = watch::channel(false);
    let cfg_clone = config.clone();

    tokio::spawn(async move {
        run_relay_host_loop(state, cfg_clone, status_tx, stop_rx).await;
    });

    Ok(RelayHostHandle {
        config,
        status_rx,
        stop_tx,
    })
}

async fn run_relay_host_loop(
    state: Arc<RemoteHubState>,
    config: RelayHostConfig,
    status_tx: watch::Sender<RelayConnectionStatus>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut hub_shutdown_rx = state.subscribe_shutdown();
    let mut attempt: u32 = 0;

    loop {
        if *stop_rx.borrow() || *hub_shutdown_rx.borrow() {
            break;
        }
        let ws_url = match config.ws_connect_url() {
            Ok(u) => u,
            Err(err) => {
                let _ = status_tx.send(RelayConnectionStatus::Error {
                    message: err.to_string(),
                });
                return;
            }
        };

        if attempt == 0 {
            let _ = status_tx.send(RelayConnectionStatus::Connecting);
        }

        match connect_ws_auto_tls(&ws_url).await {
            Ok(ws) => {
                attempt = 0;
                let res = serve_connected_relay_host(
                    &state,
                    &config,
                    ws,
                    &status_tx,
                    &mut stop_rx,
                    &mut hub_shutdown_rx,
                )
                .await;
                if *stop_rx.borrow() || *hub_shutdown_rx.borrow() {
                    break;
                }
                let err_msg = res
                    .err()
                    .map_or_else(|| "relay connection closed".to_owned(), |e| e.to_string());
                attempt = attempt.saturating_add(1);
                let _ = status_tx.send(RelayConnectionStatus::Reconnecting {
                    attempt,
                    last_error: err_msg,
                });
            }
            Err(err) => {
                attempt = attempt.saturating_add(1);
                let _ = status_tx.send(RelayConnectionStatus::Reconnecting {
                    attempt,
                    last_error: err.to_string(),
                });
            }
        }

        let backoff_secs = (1u64 << attempt.min(5)).min(30);
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() { break; }
            }
            _ = hub_shutdown_rx.changed() => {
                if *hub_shutdown_rx.borrow() { break; }
            }
        }
    }

    let _ = status_tx.send(RelayConnectionStatus::Disconnected);
}

async fn serve_connected_relay_host(
    state: &Arc<RemoteHubState>,
    config: &RelayHostConfig,
    ws: crate::relay_transport::RelayWsClient,
    status_tx: &watch::Sender<RelayConnectionStatus>,
    stop_rx: &mut watch::Receiver<bool>,
    hub_shutdown_rx: &mut watch::Receiver<bool>,
) -> DaemonResult<()> {
    let (mut sink, mut stream) = ws.split();
    let mut peers: HashMap<String, PeerContext> = HashMap::new();
    let mut revoke_rx = state.subscribe_revoke();
    let mut bridge_rx: Option<broadcast::Receiver<RemoteBridgeEvent>> =
        state.workspace_bridge().map(|b| b.subscribe_events());
    let (rtc_event_tx, mut rtc_event_rx) = mpsc::unbounded_channel::<HostRtcEvent>();

    publish_connected(status_tx, config, 0);

    let outcome: DaemonResult<()> = loop {
        tokio::select! {
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    let _ = sink.close().await;
                    break Ok(());
                }
            }
            changed = hub_shutdown_rx.changed() => {
                if changed.is_err() || *hub_shutdown_rx.borrow() {
                    let _ = sink.close().await;
                    break Ok(());
                }
            }
            changed = revoke_rx.changed() => {
                if changed.is_err() {
                    break Ok(());
                }
                let active_devices = state.pairing.list_devices();
                let mut revoked_peers = Vec::new();
                for (pid, ctx) in &peers {
                    if let Some(ref dev_id) = ctx.session.device_id
                        && !active_devices.iter().any(|d| &d.device_id == dev_id && !d.revoked)
                    {
                        revoked_peers.push(pid.clone());
                    }
                }
                for pid in revoked_peers {
                    if let Some(mut ctx) = peers.remove(&pid) {
                        if let Some(rtc) = ctx.rtc.take() {
                            rtc.close().await;
                        }
                        super::mux_dispatch_terminal::cleanup_peer_terminals(state, &mut ctx.session)
                            .await;
                    }
                    if let Ok(kick) = serde_json::to_string(&RelayV2Wire::Kick { peer_id: pid }) {
                        let _ = sink.send(Message::Text(kick.into())).await;
                    }
                }
                publish_connected(status_tx, config, peers.len());
            }
            maybe_rtc = rtc_event_rx.recv() => {
                if let Some(rtc_ev) = maybe_rtc {
                    handle_rtc_event(state, config, &mut peers, &mut sink, &rtc_event_tx, rtc_ev).await;
                }
            }
            ev = async {
                match bridge_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match ev {
                    Ok(bridge_event) => {
                        forward_bridge_event(state, &mut peers, &mut sink, bridge_event).await;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        forward_bridge_event(
                            state,
                            &mut peers,
                            &mut sink,
                            RemoteBridgeEvent::ThreadsListChanged,
                        )
                        .await;
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        bridge_rx = None;
                    }
                }
            }
            item = stream.next() => {
                let Some(res) = item else { break Ok(()) };
                let msg = match res {
                    Ok(msg) => msg,
                    Err(e) => {
                        break Err(crate::error::DaemonError::Protocol(format!(
                            "relay host read: {e}"
                        )));
                    }
                };
                match msg {
                    Message::Text(text) => {
                        let Ok(wire) = serde_json::from_str::<RelayV2Wire>(text.as_str()) else {
                            continue;
                        };
                        match wire {
                            RelayV2Wire::PeerJoined { peer_id, ice_servers } => {
                                if let Some(mut old) = peers.insert(
                                    peer_id,
                                    PeerContext {
                                        channel: None,
                                        session: MuxPeerSession::default(),
                                        ice_servers,
                                        rtc: None,
                                    },
                                ) && let Some(rtc) = old.rtc.take()
                                {
                                    rtc.close().await;
                                }
                                publish_connected(status_tx, config, peers.len());
                            }
                            RelayV2Wire::PeerLeft { peer_id } => {
                                if let Some(mut ctx) = peers.remove(&peer_id) {
                                    if let Some(rtc) = ctx.rtc.take() {
                                        rtc.close().await;
                                    }
                                    super::mux_dispatch_terminal::cleanup_peer_terminals(
                                        state,
                                        &mut ctx.session,
                                    )
                                    .await;
                                }
                                publish_connected(status_tx, config, peers.len());
                            }
                            RelayV2Wire::Forward { peer_id, payload } => {
                                handle_peer_payload(
                                    state,
                                    config,
                                    &mut peers,
                                    &mut sink,
                                    &rtc_event_tx,
                                    peer_id,
                                    payload,
                                )
                                .await;
                            }
                            RelayV2Wire::Error { code, message } => {
                                break Err(crate::error::DaemonError::Protocol(format!(
                                    "relay rejected host ({code}): {message}"
                                )));
                            }
                            _ => {}
                        }
                    }
                    Message::Ping(data) => {
                        let _ = sink.send(Message::Pong(data)).await;
                    }
                    Message::Close(_) => break Ok(()),
                    _ => {}
                }
            }
        }
    };

    for (_, mut ctx) in peers.drain() {
        if let Some(rtc) = ctx.rtc.take() {
            rtc.close().await;
        }
        super::mux_dispatch_terminal::cleanup_peer_terminals(state, &mut ctx.session).await;
    }
    outcome
}

async fn handle_rtc_event(
    state: &Arc<RemoteHubState>,
    config: &RelayHostConfig,
    peers: &mut HashMap<String, PeerContext>,
    sink: &mut futures::stream::SplitSink<crate::relay_transport::RelayWsClient, Message>,
    rtc_event_tx: &mpsc::UnboundedSender<HostRtcEvent>,
    event: HostRtcEvent,
) {
    match event {
        HostRtcEvent::IceCandidate {
            peer_id,
            candidate,
            sdp_mid,
            sdp_mline_index,
        } => {
            if let Some(ctx) = peers.get(&peer_id)
                && let Some(ref ch) = ctx.channel
            {
                let msg = RemoteMuxServerMsg::RtcIceCandidate {
                    candidate,
                    sdp_mid,
                    sdp_mline_index,
                };
                send_encrypted_mux_ws_only(state, sink, &peer_id, ch, &msg).await;
            }
        }
        HostRtcEvent::DataChannelOpen { peer_id } => {
            tracing::info!(peer_id = %peer_id, "WebRTC P2P/coturn E2EE DataChannel open");
        }
        HostRtcEvent::DataChannelMessage { peer_id, payload } => {
            handle_peer_payload(state, config, peers, sink, rtc_event_tx, peer_id, payload).await;
        }
        HostRtcEvent::DataChannelClosed { peer_id } => {
            tracing::debug!(peer_id = %peer_id, "WebRTC DataChannel closed; falling back to WSS Relay");
        }
    }
}

fn publish_connected(
    status_tx: &watch::Sender<RelayConnectionStatus>,
    config: &RelayHostConfig,
    online_peers: usize,
) {
    let _ = status_tx.send(RelayConnectionStatus::Connected {
        relay_url: config.relay_url.clone(),
        host_id: config.host_id.clone(),
        online_peers,
    });
}

async fn send_wire(
    sink: &mut futures::stream::SplitSink<crate::relay_transport::RelayWsClient, Message>,
    wire: &RelayV2Wire,
) -> bool {
    let Ok(text) = serde_json::to_string(wire) else {
        return false;
    };
    sink.send(Message::Text(text.into())).await.is_ok()
}

async fn send_encrypted_mux_ws_only(
    state: &Arc<RemoteHubState>,
    sink: &mut futures::stream::SplitSink<crate::relay_transport::RelayWsClient, Message>,
    peer_id: &str,
    channel: &E2eeChannel,
    msg: &RemoteMuxServerMsg,
) {
    let Ok(plain_json) = encode_redacted_mux_msg(msg, state.redactor.as_ref()) else {
        return;
    };
    let Ok(envelope) = channel.encrypt(plain_json.as_bytes()) else {
        return;
    };
    let Ok(payload) = serde_json::to_value(&envelope) else {
        return;
    };
    let _ = send_wire(
        sink,
        &RelayV2Wire::Forward {
            peer_id: peer_id.to_owned(),
            payload,
        },
    )
    .await;
}

async fn send_encrypted_mux(
    state: &Arc<RemoteHubState>,
    sink: &mut futures::stream::SplitSink<crate::relay_transport::RelayWsClient, Message>,
    peer_id: &str,
    ctx: &PeerContext,
    msg: &RemoteMuxServerMsg,
) {
    let Some(ref channel) = ctx.channel else {
        return;
    };
    let Ok(plain_json) = encode_redacted_mux_msg(msg, state.redactor.as_ref()) else {
        return;
    };
    let Ok(envelope) = channel.encrypt(plain_json.as_bytes()) else {
        return;
    };
    // Prefer direct P2P/coturn WebRTC DataChannel when open (never for RTC signaling frames).
    if !matches!(
        msg,
        RemoteMuxServerMsg::RtcAnswer { .. } | RemoteMuxServerMsg::RtcIceCandidate { .. }
    ) && let Some(ref rtc) = ctx.rtc
        && let Ok(env_text) = serde_json::to_string(&envelope)
        && rtc.try_send_text(&env_text).await
    {
        return;
    }
    let Ok(payload) = serde_json::to_value(&envelope) else {
        return;
    };
    let _ = send_wire(
        sink,
        &RelayV2Wire::Forward {
            peer_id: peer_id.to_owned(),
            payload,
        },
    )
    .await;
}

async fn handle_peer_payload(
    state: &Arc<RemoteHubState>,
    config: &RelayHostConfig,
    peers: &mut HashMap<String, PeerContext>,
    sink: &mut futures::stream::SplitSink<crate::relay_transport::RelayWsClient, Message>,
    rtc_event_tx: &mpsc::UnboundedSender<HostRtcEvent>,
    peer_id: String,
    payload: Value,
) {
    // 1. Handshake phase (cleartext public keys only; PSK stays strictly out-of-band).
    if payload.get("e2ee_handshake").is_some() {
        let Ok(RelayHandshakeMsg::ClientHello {
            mode,
            client_pub_b64,
            pair_id,
            device_id,
        }) = serde_json::from_value::<RelayHandshakeMsg>(payload)
        else {
            return;
        };

        let psk_bytes: Option<[u8; 32]> = match mode.as_str() {
            "pair" => pair_id
                .as_deref()
                .and_then(|pid| state.pairing.challenge_bootstrap_secret(pid))
                .and_then(|hex| decode_hex_32(&hex).ok()),
            "device" => device_id
                .as_deref()
                .and_then(|did| state.pairing.device_psk_bytes(did)),
            _ => None,
        };

        let Some(psk) = psk_bytes else {
            let reject = RelayHandshakeMsg::Reject {
                code: if mode == "pair" {
                    "invalid_pair_id".to_owned()
                } else {
                    "device_revoked_or_unknown".to_owned()
                },
                message: "handshake rejected by host".to_owned(),
            };
            if let Ok(val) = serde_json::to_value(reject) {
                let _ = send_wire(
                    sink,
                    &RelayV2Wire::Forward {
                        peer_id,
                        payload: val,
                    },
                )
                .await;
            }
            return;
        };

        let Ok(host_kp) = E2eeKeypair::generate() else {
            return;
        };
        let host_pub_b64 = host_kp.public_b64();
        let Ok((channel, _sas)) = host_kp.derive_channel_from_b64_with_psk(
            &client_pub_b64,
            Some(&psk),
            &config.host_id,
            E2eeRole::Host,
        ) else {
            return;
        };

        let preserved_ice = if let Some(mut old) = peers.remove(&peer_id) {
            if let Some(rtc) = old.rtc.take() {
                rtc.close().await;
            }
            super::mux_dispatch_terminal::cleanup_peer_terminals(state, &mut old.session).await;
            old.ice_servers
        } else {
            Vec::new()
        };
        peers.insert(
            peer_id.clone(),
            PeerContext {
                channel: Some(channel),
                session: MuxPeerSession::default(),
                ice_servers: preserved_ice,
                rtc: None,
            },
        );
        if let Ok(val) = serde_json::to_value(RelayHandshakeMsg::HostHello {
            host_pub_b64,
            mode,
        }) {
            let _ = send_wire(
                sink,
                &RelayV2Wire::Forward {
                    peer_id,
                    payload: val,
                },
            )
            .await;
        }
        return;
    }

    // 2. Encrypted E2EE envelope phase.
    let Ok(envelope) = serde_json::from_value::<E2eeEnvelope>(payload) else {
        return;
    };
    let Some(ctx) = peers.get_mut(&peer_id) else {
        return;
    };
    let Some(ref channel) = ctx.channel else {
        return;
    };
    let Ok(plaintext) = channel.decrypt(&envelope) else {
        // Tampered, replayed, or wrong-PSK ciphertext -> fail closed & kick peer.
        if let Some(mut removed) = peers.remove(&peer_id) {
            if let Some(rtc) = removed.rtc.take() {
                rtc.close().await;
            }
            super::mux_dispatch_terminal::cleanup_peer_terminals(state, &mut removed.session).await;
        }
        let _ = send_wire(sink, &RelayV2Wire::Kick { peer_id }).await;
        return;
    };
    let Ok(client_msg) = serde_json::from_slice::<RemoteMuxClientMsg>(&plaintext) else {
        return;
    };
    if let Some(ref dev_id) = ctx.session.device_id {
        if let Some(dev) = state
            .pairing
            .list_devices()
            .into_iter()
            .find(|d| &d.device_id == dev_id)
        {
            ctx.session.role = Some(dev.role);
        } else {
            // Device was revoked; drop peer immediately and terminate any open host PTYs.
            if let Some(mut removed) = peers.remove(&peer_id) {
                if let Some(rtc) = removed.rtc.take() {
                    rtc.close().await;
                }
                super::mux_dispatch_terminal::cleanup_peer_terminals(state, &mut removed.session)
                    .await;
            }
            let _ = send_wire(sink, &RelayV2Wire::Kick { peer_id }).await;
            return;
        }
    }

    // Handle E2EE-wrapped WebRTC NAT hole-punching signaling (authenticated devices only).
    match &client_msg {
        RemoteMuxClientMsg::RtcOffer { req_id, sdp } => {
            if !ctx.session.is_authenticated() {
                let err = RemoteMuxServerMsg::Error {
                    req_id: req_id.clone(),
                    code: "unauthorized".to_owned(),
                    message: "authenticate before establishing WebRTC channel".to_owned(),
                };
                if let Some(ref ch) = ctx.channel {
                    send_encrypted_mux_ws_only(state, sink, &peer_id, ch, &err).await;
                }
                return;
            }
            if let Some(prev) = ctx.rtc.take() {
                prev.close().await;
            }
            let ice_servers = ctx.ice_servers.clone();
            let offer_sdp = sdp.clone();
            let req_id_owned = req_id.clone();
            match HostRtcPeer::accept_offer(
                peer_id.clone(),
                &ice_servers,
                offer_sdp,
                rtc_event_tx.clone(),
            )
            .await
            {
                Ok((rtc_peer, answer_sdp)) => {
                    ctx.rtc = Some(rtc_peer);
                    let resp = RemoteMuxServerMsg::RtcAnswer {
                        req_id: req_id_owned,
                        sdp: answer_sdp,
                    };
                    if let Some(ref ch) = ctx.channel {
                        send_encrypted_mux_ws_only(state, sink, &peer_id, ch, &resp).await;
                    }
                }
                Err(err) => {
                    let resp = RemoteMuxServerMsg::Error {
                        req_id: req_id_owned,
                        code: "rtc_offer_failed".to_owned(),
                        message: err.to_string(),
                    };
                    if let Some(ref ch) = ctx.channel {
                        send_encrypted_mux_ws_only(state, sink, &peer_id, ch, &resp).await;
                    }
                }
            }
            return;
        }
        RemoteMuxClientMsg::RtcIceCandidate {
            candidate,
            sdp_mid,
            sdp_mline_index,
        } => {
            if let Some(ref rtc) = ctx.rtc {
                rtc.add_ice_candidate(candidate.clone(), sdp_mid.clone(), *sdp_mline_index)
                    .await;
            }
            return;
        }
        _ => {}
    }

    let responses = dispatch_mux_message(state, &mut ctx.session, client_msg).await;
    if let Some(ctx_after) = peers.get(&peer_id) {
        for resp in &responses {
            send_encrypted_mux(state, sink, &peer_id, ctx_after, resp).await;
        }
    }
}

async fn forward_bridge_event(
    state: &Arc<RemoteHubState>,
    peers: &mut HashMap<String, PeerContext>,
    sink: &mut futures::stream::SplitSink<crate::relay_transport::RelayWsClient, Message>,
    event: RemoteBridgeEvent,
) {
    let Some(bridge) = state.workspace_bridge() else {
        return;
    };
    match event {
        RemoteBridgeEvent::ThreadsListChanged => {
            let threads = bridge.list_threads().await;
            let msg = RemoteMuxServerMsg::Threads {
                req_id: String::new(),
                threads,
            };
            for (peer_id, ctx) in peers.iter() {
                if ctx.session.is_authenticated() {
                    send_encrypted_mux(state, sink, peer_id, ctx, &msg).await;
                }
            }
        }
        RemoteBridgeEvent::ThreadUpdated {
            thread_id,
            revision: _,
            has_pending_approval,
        } => {
            let snapshot = bridge.get_thread_snapshot(&thread_id).await;
            let threads = bridge.list_threads().await;
            let threads_msg = RemoteMuxServerMsg::Threads {
                req_id: String::new(),
                threads,
            };
            for (peer_id, ctx) in peers.iter() {
                if !ctx.session.is_authenticated() {
                    continue;
                }
                if ctx.session.subscribed_thread_id.as_deref() == Some(thread_id.as_str())
                    && let Some(ref snap) = snapshot
                {
                    let snap_msg = RemoteMuxServerMsg::ThreadSnapshot {
                        req_id: String::new(),
                        snapshot: snap.clone(),
                    };
                    send_encrypted_mux(state, sink, peer_id, ctx, &snap_msg).await;
                }
                send_encrypted_mux(state, sink, peer_id, ctx, &threads_msg).await;
                if has_pending_approval {
                    let notice = RemoteMuxServerMsg::Notice {
                        kind: "approval_needed".to_owned(),
                        message: "Pending approval on host thread".to_owned(),
                        thread_id: Some(thread_id.clone()),
                    };
                    send_encrypted_mux(state, sink, peer_id, ctx, &notice).await;
                }
            }
        }
        RemoteBridgeEvent::TerminalOutput { terminal_id, data } => {
            for (peer_id, ctx) in peers.iter() {
                if ctx.session.is_authenticated() && ctx.session.terminal_ids.contains(&terminal_id)
                {
                    let msg = RemoteMuxServerMsg::TerminalOutput {
                        terminal_id: terminal_id.clone(),
                        data: data.clone(),
                    };
                    send_encrypted_mux(state, sink, peer_id, ctx, &msg).await;
                }
            }
        }
        RemoteBridgeEvent::TerminalExited {
            terminal_id,
            exit_code,
            reason,
        } => {
            for (peer_id, ctx) in peers.iter_mut() {
                if ctx.session.is_authenticated() && ctx.session.terminal_ids.remove(&terminal_id) {
                    let msg = RemoteMuxServerMsg::TerminalExited {
                        terminal_id: terminal_id.clone(),
                        exit_code,
                        reason: reason.clone(),
                    };
                    send_encrypted_mux(state, sink, peer_id, ctx, &msg).await;
                }
            }
        }
    }
}
