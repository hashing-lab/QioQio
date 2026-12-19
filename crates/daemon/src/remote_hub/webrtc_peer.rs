//! Host-side WebRTC DataChannel peer for coturn-assisted NAT hole-punching (`STUN` / `TURNS`).
//!
//! Signaling (`RtcOffer`, `RtcAnswer`, `RtcIceCandidate`) travels exclusively inside the existing
//! X25519 + AES-256-GCM E2EE Relay channel, and DataChannel payloads continue using `E2eeEnvelope`
//! on top of WebRTC DTLS so zero-knowledge guarantees hold even over TURN relays.

use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::mpsc;
use webrtc::api::APIBuilder;
use webrtc::data_channel::RTCDataChannel;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::data_channel::data_channel_state::RTCDataChannelState;
use webrtc::ice_transport::ice_candidate::RTCIceCandidateInit;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;

use crate::error::{DaemonError, DaemonResult};
use crate::turn_creds::IceServerConfig;

/// Events emitted asynchronously by a host-side [`HostRtcPeer`] back to `relay_host.rs`.
pub(super) enum HostRtcEvent {
    IceCandidate {
        peer_id: String,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    },
    DataChannelOpen {
        peer_id: String,
    },
    DataChannelMessage {
        peer_id: String,
        payload: Value,
    },
    DataChannelClosed {
        peer_id: String,
    },
}

/// Active WebRTC peer connection and optional open E2EE DataChannel for one remote client.
pub(super) struct HostRtcPeer {
    pc: Arc<RTCPeerConnection>,
    dc: Arc<Mutex<Option<Arc<RTCDataChannel>>>>,
}

impl HostRtcPeer {
    /// Accepts a client SDP offer, configures STUN/TURN (`coturn`) ICE servers, wires trickle ICE
    /// and DataChannel callbacks, and returns `(HostRtcPeer, answer_sdp)`.
    pub(super) async fn accept_offer(
        peer_id: String,
        ice_servers: &[IceServerConfig],
        offer_sdp: String,
        event_tx: mpsc::UnboundedSender<HostRtcEvent>,
    ) -> DaemonResult<(Self, String)> {
        let api = APIBuilder::new().build();
        let rtc_servers: Vec<RTCIceServer> = ice_servers
            .iter()
            .filter(|s| !s.urls.is_empty())
            .map(|s| RTCIceServer {
                urls: s.urls.clone(),
                username: s.username.clone().unwrap_or_default(),
                credential: s.credential.clone().unwrap_or_default(),
            })
            .collect();

        let pc = Arc::new(
            api.new_peer_connection(RTCConfiguration {
                ice_servers: rtc_servers,
                ..RTCConfiguration::default()
            })
            .await
            .map_err(|e| DaemonError::Protocol(format!("webrtc peer init failed: {e}")))?,
        );
        let dc_slot: Arc<Mutex<Option<Arc<RTCDataChannel>>>> = Arc::new(Mutex::new(None));

        // Trickle local ICE candidates back to client through encrypted WSS signaling.
        let pid_ice = peer_id.clone();
        let tx_ice = event_tx.clone();
        pc.on_ice_candidate(Box::new(move |cand| {
            let pid = pid_ice.clone();
            let tx = tx_ice.clone();
            Box::pin(async move {
                if let Some(c) = cand
                    && let Ok(init) = c.to_json()
                    && !init.candidate.is_empty()
                {
                    let _ = tx.send(HostRtcEvent::IceCandidate {
                        peer_id: pid,
                        candidate: init.candidate,
                        sdp_mid: init.sdp_mid,
                        sdp_mline_index: init.sdp_mline_index,
                    });
                }
            })
        }));

        // Clear DataChannel slot if peer connection drops/fails so traffic falls back to WSS.
        let pid_state = peer_id.clone();
        let tx_state = event_tx.clone();
        let dc_state = Arc::clone(&dc_slot);
        pc.on_peer_connection_state_change(Box::new(move |st| {
            let pid = pid_state.clone();
            let tx = tx_state.clone();
            let slot = Arc::clone(&dc_state);
            Box::pin(async move {
                if matches!(
                    st,
                    RTCPeerConnectionState::Failed
                        | RTCPeerConnectionState::Disconnected
                        | RTCPeerConnectionState::Closed
                ) {
                    if let Ok(mut g) = slot.lock() {
                        *g = None;
                    }
                    let _ = tx.send(HostRtcEvent::DataChannelClosed { peer_id: pid });
                }
            })
        }));

        // Accept browser-created DataChannel ("qioqio-e2ee").
        let pid_dc = peer_id.clone();
        let tx_dc = event_tx.clone();
        let dc_holder = Arc::clone(&dc_slot);
        pc.on_data_channel(Box::new(move |channel: Arc<RTCDataChannel>| {
            let pid = pid_dc.clone();
            let tx = tx_dc.clone();
            let slot = Arc::clone(&dc_holder);
            Box::pin(async move {
                let ch_open = Arc::clone(&channel);
                let slot_open = Arc::clone(&slot);
                let pid_open = pid.clone();
                let tx_open = tx.clone();
                channel.on_open(Box::new(move || {
                    let ch = Arc::clone(&ch_open);
                    let sl = Arc::clone(&slot_open);
                    let p = pid_open.clone();
                    let t = tx_open.clone();
                    Box::pin(async move {
                        if let Ok(mut g) = sl.lock() {
                            *g = Some(ch);
                        }
                        let _ = t.send(HostRtcEvent::DataChannelOpen { peer_id: p });
                    })
                }));

                let pid_msg = pid.clone();
                let tx_msg = tx.clone();
                channel.on_message(Box::new(move |msg: DataChannelMessage| {
                    let p = pid_msg.clone();
                    let t = tx_msg.clone();
                    Box::pin(async move {
                        if let Ok(text) = std::str::from_utf8(&msg.data)
                            && let Ok(val) = serde_json::from_str::<Value>(text)
                        {
                            let _ = t.send(HostRtcEvent::DataChannelMessage {
                                peer_id: p,
                                payload: val,
                            });
                        }
                    })
                }));

                let slot_close = Arc::clone(&slot);
                let pid_close = pid;
                let tx_close = tx;
                channel.on_close(Box::new(move || {
                    let sl = Arc::clone(&slot_close);
                    let p = pid_close.clone();
                    let t = tx_close.clone();
                    Box::pin(async move {
                        if let Ok(mut g) = sl.lock() {
                            *g = None;
                        }
                        let _ = t.send(HostRtcEvent::DataChannelClosed { peer_id: p });
                    })
                }));
            })
        }));

        let offer = RTCSessionDescription::offer(offer_sdp)
            .map_err(|e| DaemonError::Protocol(format!("invalid webrtc offer sdp: {e}")))?;
        pc.set_remote_description(offer)
            .await
            .map_err(|e| DaemonError::Protocol(format!("set remote offer failed: {e}")))?;

        let answer = pc
            .create_answer(None)
            .await
            .map_err(|e| DaemonError::Protocol(format!("create webrtc answer failed: {e}")))?;
        let answer_sdp = answer.sdp.clone();
        pc.set_local_description(answer)
            .await
            .map_err(|e| DaemonError::Protocol(format!("set local answer failed: {e}")))?;

        Ok((Self { pc, dc: dc_slot }, answer_sdp))
    }

    pub(super) async fn add_ice_candidate(
        &self,
        candidate: String,
        sdp_mid: Option<String>,
        sdp_mline_index: Option<u16>,
    ) {
        if candidate.trim().is_empty() {
            return;
        }
        let _ = self
            .pc
            .add_ice_candidate(RTCIceCandidateInit {
                candidate,
                sdp_mid,
                sdp_mline_index,
                username_fragment: None,
            })
            .await;
    }

    /// Sends encrypted text directly over the open DataChannel; returns `false` if unavailable so
    /// the caller falls back cleanly to the WSS Relay tunnel.
    pub(super) async fn try_send_text(&self, text: &str) -> bool {
        let maybe_dc = self.dc.lock().ok().and_then(|g| g.clone());
        let Some(dc) = maybe_dc else {
            return false;
        };
        if dc.ready_state() != RTCDataChannelState::Open {
            return false;
        }
        dc.send_text(text.to_owned()).await.is_ok()
    }

    pub(super) async fn close(&self) {
        if let Ok(mut g) = self.dc.lock() {
            *g = None;
        }
        let _ = self.pc.close().await;
    }
}
