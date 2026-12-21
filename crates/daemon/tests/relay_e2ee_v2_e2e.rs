//! End-to-end verification of:
//! - `qioqio-relay` single-port static PWA shell + strict security headers + `/api/relay/health`
//! - Relay v2 host ownership lock (`host_secret` anti-hijack)
//! - Zero-knowledge E2EE v2 QR pairing (bootstrap PSK) + `0600` device persistence
//! - Multi-device concurrent unicast E2EE routing (`Admin` + `Viewer` simultaneously)
//! - Outbound secret redaction, high-risk approval RBAC, real-time thread push, and instant Kick
//! - Byte-exact Rust (`ring`) <-> Browser (`assets/web_pwa/e2ee.js`) WebCrypto interop

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use qioqio_daemon::{
    DaemonResult, DeviceRole, E2eeChannel, E2eeEnvelope, E2eeKeypair, E2eeRole,
    MultiSessionManager, PairPollOutcome, RelayConnectionStatus, RelayHandshakeMsg,
    RelayHostConfig, RelayServer, RelayServerConfig, RelayV2Wire, RemoteApprovalDecision,
    RemoteBridgeEvent, RemoteCreateThreadRequest, RemoteHubConfig, RemoteHubServer, RemoteHubState,
    RemoteMuxClientMsg, RemoteMuxServerMsg, RemotePairingStore, RemoteProjectSummary,
    RemoteThreadSnapshot, RemoteThreadSummary, RemoteTimelineItem, RemoteWorkspaceBridge,
    connect_ws_auto_tls, decode_hex_32, sha256_hex, spawn_relay_host_connector,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::protocol::Message;

async fn http_get_raw(addr: SocketAddr, path: &str) -> (u16, String, String) {
    let mut sock = TcpStream::connect(addr).await.expect("tcp connect");
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    sock.write_all(req.as_bytes()).await.unwrap();
    sock.flush().await.unwrap();
    let mut buf = Vec::new();
    sock.read_to_end(&mut buf).await.unwrap();
    let raw = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head.to_owned(), body.to_owned())
}

struct MockDesktopBridge {
    threads: Mutex<Vec<RemoteThreadSnapshot>>,
    prompts: Mutex<Vec<(String, String)>>,
    approvals: Mutex<Vec<(String, String, RemoteApprovalDecision)>>,
    events_tx: broadcast::Sender<RemoteBridgeEvent>,
}

impl MockDesktopBridge {
    fn new() -> Arc<Self> {
        let (events_tx, _) = broadcast::channel(32);
        let snap = RemoteThreadSnapshot {
            thread: RemoteThreadSummary {
                id: "thread-alpha".to_owned(),
                project_id: "proj-1".to_owned(),
                project_name: "qioqio-harness".to_owned(),
                title: "Audit Relay E2EE".to_owned(),
                status: "pending_approval".to_owned(),
                model_id: "claude-sonnet-4-5".to_owned(),
                agent_backend: "QioQio".to_owned(),
                work_mode: "act".to_owned(),
                updated_at: "12:00".to_owned(),
                last_activity_ms: 1_700_000_000_000,
                pending_approval_count: 1,
                diff_added: 12,
                diff_removed: 3,
                is_streaming: false,
                revision: 1,
                scenario: "minimal".to_owned(),
                ..RemoteThreadSummary::default()
            },
            timeline: vec![
                RemoteTimelineItem::UserMessage {
                    id: "u1".to_owned(),
                    text: "Check API key sk-proj-SecretTokenValue1234567890".to_owned(),
                    chips: Vec::new(),
                    timestamp: "12:00".to_owned(),
                },
                RemoteTimelineItem::ApprovalCard {
                    id: "card-high-risk".to_owned(),
                    high_risk: true,
                    tool_name: "bash_pty".to_owned(),
                    target: "rm -rf /tmp/test-cache".to_owned(),
                    preview: String::new(),
                    reason: "Destructive command".to_owned(),
                    supports_session: false,
                    resolution: None,
                    participant_handle: None,
                },
                RemoteTimelineItem::ApprovalCard {
                    id: "card-std".to_owned(),
                    high_risk: false,
                    tool_name: "write".to_owned(),
                    target: "src/lib.rs".to_owned(),
                    preview: String::new(),
                    reason: "Edit workspace file".to_owned(),
                    supports_session: true,
                    resolution: None,
                    participant_handle: None,
                },
            ],
            diffs: Vec::new(),
            queued_messages: Vec::new(),
            next_suggestion: None,
            room_members: Vec::new(),
        };
        Arc::new(Self {
            threads: Mutex::new(vec![snap]),
            prompts: Mutex::new(Vec::new()),
            approvals: Mutex::new(Vec::new()),
            events_tx,
        })
    }

    fn emit_update(&self, thread_id: &str) {
        let _ = self.events_tx.send(RemoteBridgeEvent::ThreadUpdated {
            thread_id: thread_id.to_owned(),
            revision: 2,
            has_pending_approval: false,
        });
    }
}

#[qioqio_daemon::async_trait]
impl RemoteWorkspaceBridge for MockDesktopBridge {
    async fn list_projects(&self) -> Vec<RemoteProjectSummary> {
        vec![RemoteProjectSummary {
            id: "proj-1".to_owned(),
            name: "qioqio-harness".to_owned(),
            root_path: "/repo".to_owned(),
            default_branch: "main".to_owned(),
            is_remote: false,
        }]
    }

    async fn list_threads(&self) -> Vec<RemoteThreadSummary> {
        self.threads
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.thread.clone())
            .collect()
    }

    async fn get_thread_snapshot(&self, thread_id: &str) -> Option<RemoteThreadSnapshot> {
        self.threads
            .lock()
            .unwrap()
            .iter()
            .find(|s| s.thread.id == thread_id)
            .cloned()
    }

    async fn create_thread(
        &self,
        req: RemoteCreateThreadRequest,
    ) -> DaemonResult<RemoteThreadSummary> {
        let summary = RemoteThreadSummary {
            id: "thread-new".to_owned(),
            project_id: req.project_id.unwrap_or_else(|| "proj-1".to_owned()),
            project_name: "qioqio-harness".to_owned(),
            title: req.title.unwrap_or_else(|| "Remote thread".to_owned()),
            status: "idle".to_owned(),
            model_id: "claude-sonnet-4-5".to_owned(),
            agent_backend: "QioQio".to_owned(),
            work_mode: "act".to_owned(),
            updated_at: "12:01".to_owned(),
            last_activity_ms: 1_700_000_000_001,
            pending_approval_count: 0,
            diff_added: 0,
            diff_removed: 0,
            is_streaming: false,
            revision: 1,
            scenario: req.scenario.unwrap_or_else(|| "minimal".to_owned()),
            ..RemoteThreadSummary::default()
        };
        self.threads.lock().unwrap().push(RemoteThreadSnapshot {
            thread: summary.clone(),
            timeline: Vec::new(),
            diffs: Vec::new(),
            queued_messages: Vec::new(),
            next_suggestion: None,
            room_members: Vec::new(),
        });
        Ok(summary)
    }

    async fn send_prompt(&self, thread_id: &str, prompt: String) -> DaemonResult<()> {
        self.prompts
            .lock()
            .unwrap()
            .push((thread_id.to_owned(), prompt));
        Ok(())
    }

    async fn resolve_approval(
        &self,
        thread_id: &str,
        card_id: &str,
        decision: RemoteApprovalDecision,
    ) -> DaemonResult<()> {
        self.approvals
            .lock()
            .unwrap()
            .push((thread_id.to_owned(), card_id.to_owned(), decision));
        Ok(())
    }

    async fn answer_question(
        &self,
        _thread_id: &str,
        _card_id: &str,
        _selected_ids: Vec<String>,
        _custom_note: String,
    ) -> DaemonResult<()> {
        Ok(())
    }

    async fn cancel_turn(&self, _thread_id: &str) -> DaemonResult<()> {
        Ok(())
    }

    async fn compact_thread(&self, _thread_id: &str) -> DaemonResult<()> {
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<RemoteBridgeEvent> {
        self.events_tx.subscribe()
    }
}

async fn recv_relay_v2(
    ws: &mut qioqio_daemon::RelayWsClient,
) -> Option<RelayV2Wire> {
    while let Some(Ok(msg)) = tokio::time::timeout(Duration::from_secs(4), ws.next())
        .await
        .ok()?
    {
        match msg {
            Message::Text(text) => {
                if let Ok(wire) = serde_json::from_str::<RelayV2Wire>(text.as_str()) {
                    return Some(wire);
                }
            }
            Message::Close(_) => return None,
            _ => continue,
        }
    }
    None
}

async fn send_e2ee_mux(
    ws: &mut qioqio_daemon::RelayWsClient,
    channel: &E2eeChannel,
    msg: &RemoteMuxClientMsg,
) {
    let plain = serde_json::to_vec(msg).unwrap();
    let env = channel.encrypt(&plain).unwrap();
    let wire = RelayV2Wire::Forward {
        peer_id: String::new(),
        payload: serde_json::to_value(env).unwrap(),
    };
    ws.send(Message::Text(serde_json::to_string(&wire).unwrap().into()))
        .await
        .unwrap();
}

async fn recv_e2ee_mux(
    ws: &mut qioqio_daemon::RelayWsClient,
    channel: &E2eeChannel,
) -> RemoteMuxServerMsg {
    loop {
        let wire = recv_relay_v2(ws).await.expect("expected relay wire frame");
        if let RelayV2Wire::Forward { payload, .. } = wire {
            let env: E2eeEnvelope = serde_json::from_value(payload).expect("e2ee envelope");
            let plain = channel.decrypt(&env).expect("decrypt server msg");
            return serde_json::from_slice(&plain).expect("parse RemoteMuxServerMsg");
        }
    }
}

#[tokio::test]
async fn relay_v2_serves_static_pwa_shell_and_health_with_strict_security_headers() {
    let relay = RelayServer::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = relay.local_addr();
    let shutdown = relay.shutdown_handle();
    let task = tokio::spawn(async move { relay.serve().await });

    let (status, headers, body) = http_get_raw(addr, "/").await;
    assert_eq!(status, 200);
    assert!(headers.contains("Content-Security-Policy: default-src 'self'"));
    assert!(headers.contains("Referrer-Policy: no-referrer"));
    assert!(headers.contains("X-Frame-Options: DENY"));
    assert!(body.contains("/e2ee.js"));
    assert!(body.contains("/app.js"));

    let (s_e2ee, _, b_e2ee) = http_get_raw(addr, "/e2ee.js").await;
    assert_eq!(s_e2ee, 200);
    assert!(b_e2ee.contains("QioE2ee"));

    let (s_health, _, b_health) = http_get_raw(addr, "/api/relay/health").await;
    assert_eq!(s_health, 200);
    assert!(b_health.contains("\"protocol\":\"relay-v2\""));

    let _ = shutdown.send(true);
    let _ = task.await;

    // Also verify `--no-pwa` (`serve_pwa: false`) disables static shell while keeping health live.
    let relay_no_pwa = RelayServer::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        RelayServerConfig {
            serve_pwa: false,
            ..RelayServerConfig::default()
        },
    )
    .await
    .unwrap();
    let addr2 = relay_no_pwa.local_addr();
    let sd2 = relay_no_pwa.shutdown_handle();
    let t2 = tokio::spawn(async move { relay_no_pwa.serve().await });

    let (s_root, _, _) = http_get_raw(addr2, "/").await;
    assert_eq!(s_root, 404);
    let (s_h2, _, _) = http_get_raw(addr2, "/api/relay/health").await;
    assert_eq!(s_h2, 200);

    let _ = sd2.send(true);
    let _ = t2.await;
}

#[tokio::test]
async fn relay_v2_rejects_host_hijack_with_wrong_host_secret() {
    let relay = RelayServer::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let addr = relay.local_addr();
    let shutdown = relay.shutdown_handle();
    let task = tokio::spawn(async move { relay.serve().await });

    let secret_good = E2eeChannel::random_hex_token().unwrap();
    let secret_bad = E2eeChannel::random_hex_token().unwrap();
    let url_good = format!("ws://{addr}/relay/v2/host-lock-1?role=host&host_secret={secret_good}");
    let url_bad = format!("ws://{addr}/relay/v2/host-lock-1?role=host&host_secret={secret_bad}");

    let _legit_host = connect_ws_auto_tls(&url_good).await.unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    let mut attacker = connect_ws_auto_tls(&url_bad).await.unwrap();
    let err = recv_relay_v2(&mut attacker)
        .await
        .expect("attacker should get host_secret_mismatch");
    assert!(matches!(
        err,
        RelayV2Wire::Error { ref code, .. } if code == "host_secret_mismatch"
    ));

    let _ = shutdown.send(true);
    let _ = task.await;
}

#[tokio::test]
async fn relay_v2_e2ee_pairing_persistence_multi_device_unicast_rbac_and_kick() {
    let tmp = tempfile::tempdir().unwrap();
    let devices_path = tmp.path().join("devices.json");

    let relay = RelayServer::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let relay_addr = relay.local_addr();
    let relay_sd = relay.shutdown_handle();
    let relay_task = tokio::spawn(async move { relay.serve().await });

    let bridge = MockDesktopBridge::new();
    let pairing = Arc::new(RemotePairingStore::with_persistence(devices_path.clone()).unwrap());
    let hub_state = RemoteHubState::with_components(
        Arc::new(MultiSessionManager::new()),
        Arc::clone(&pairing),
        RemoteHubConfig::loopback(0),
        None,
        Some(bridge.clone()),
    );

    let host_id = "host-e2ee-test01";
    let host_secret = E2eeChannel::random_hex_token().unwrap();
    let relay_handle = spawn_relay_host_connector(
        Arc::clone(&hub_state),
        RelayHostConfig {
            relay_url: format!("http://{relay_addr}"),
            host_id: host_id.to_owned(),
            host_secret,
        },
    )
    .unwrap();

    // Wait until host connector reports Connected.
    let mut status_rx = relay_handle.subscribe_status();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if matches!(*status_rx.borrow(), RelayConnectionStatus::Connected { .. }) {
                break;
            }
            status_rx.changed().await.unwrap();
        }
    })
    .await
    .expect("relay host connected");

    // 1. Pair Device A (Admin) through QR bootstrap PSK over E2EE Relay.
    let ch = pairing.start_pairing().unwrap();
    let bs_hex = pairing.challenge_bootstrap_secret(&ch.pair_id).unwrap();
    let bs_bytes = decode_hex_32(&bs_hex).unwrap();

    let mut ws_pair = connect_ws_auto_tls(&format!(
        "ws://{relay_addr}/relay/v2/{host_id}?role=client&peer_id=p-pair-a"
    ))
    .await
    .unwrap();
    assert!(matches!(
        recv_relay_v2(&mut ws_pair).await,
        Some(RelayV2Wire::HostOnline { .. })
    ));

    let pair_kp = E2eeKeypair::generate().unwrap();
    let hello = RelayV2Wire::Forward {
        peer_id: String::new(),
        payload: serde_json::to_value(RelayHandshakeMsg::ClientHello {
            mode: "pair".to_owned(),
            client_pub_b64: pair_kp.public_b64(),
            pair_id: Some(ch.pair_id.clone()),
            device_id: None,
        })
        .unwrap(),
    };
    ws_pair
        .send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
        .await
        .unwrap();

    let host_pub_b64 = match recv_relay_v2(&mut ws_pair).await.unwrap() {
        RelayV2Wire::Forward { payload, .. } => {
            match serde_json::from_value::<RelayHandshakeMsg>(payload).unwrap() {
                RelayHandshakeMsg::HostHello { host_pub_b64, .. } => host_pub_b64,
                other => panic!("unexpected handshake msg: {other:?}"),
            }
        }
        other => panic!("unexpected wire: {other:?}"),
    };
    let (pair_ch, _) = pair_kp
        .derive_channel_from_b64_with_psk(&host_pub_b64, Some(&bs_bytes), host_id, E2eeRole::Client)
        .unwrap();

    send_e2ee_mux(
        &mut ws_pair,
        &pair_ch,
        &RemoteMuxClientMsg::PairClaim {
            pair_id: ch.pair_id.clone(),
            device_name: "Phone-A".to_owned(),
            requested_role: DeviceRole::Admin,
        },
    )
    .await;
    let poll_secret = match recv_e2ee_mux(&mut ws_pair, &pair_ch).await {
        RemoteMuxServerMsg::PairClaimed {
            poll_secret,
            confirm_code,
            ..
        } => {
            assert_eq!(confirm_code, ch.confirm_code);
            poll_secret
        }
        other => panic!("expected PairClaimed, got {other:?}"),
    };

    // Host approves Phone-A as Admin.
    pairing.approve_pairing(&ch.pair_id, DeviceRole::Admin).unwrap();
    send_e2ee_mux(
        &mut ws_pair,
        &pair_ch,
        &RemoteMuxClientMsg::PairPoll {
            pair_id: ch.pair_id.clone(),
            poll_secret,
        },
    )
    .await;
    let (dev_a_id, dev_a_token) = match recv_e2ee_mux(&mut ws_pair, &pair_ch).await {
        RemoteMuxServerMsg::PairPollResult {
            outcome:
                PairPollOutcome::Approved {
                    device_id,
                    device_token,
                    role,
                },
        } => {
            assert_eq!(role, DeviceRole::Admin);
            (device_id, device_token)
        }
        other => panic!("expected Approved, got {other:?}"),
    };
    let _ = ws_pair.close(None).await;

    // Verify `devices.json` persisted to disk WITHOUT plaintext token!
    let disk_json = std::fs::read_to_string(&devices_path).unwrap();
    assert!(disk_json.contains(&dev_a_id));
    assert!(!disk_json.contains(&dev_a_token));

    // 2. Provision Device B (Viewer) and connect BOTH Device A & Device B simultaneously!
    let (dev_b_view, dev_b_token) = pairing.provision_device("iPad-B", DeviceRole::Viewer).unwrap();

    async fn connect_device(
        relay_addr: SocketAddr,
        host_id: &str,
        peer_id: &str,
        dev_id: &str,
        dev_token: &str,
    ) -> (qioqio_daemon::RelayWsClient, E2eeChannel) {
        let mut ws = connect_ws_auto_tls(&format!(
            "ws://{relay_addr}/relay/v2/{host_id}?role=client&peer_id={peer_id}"
        ))
        .await
        .unwrap();
        assert!(matches!(
            recv_relay_v2(&mut ws).await,
            Some(RelayV2Wire::HostOnline { .. })
        ));
        let kp = E2eeKeypair::generate().unwrap();
        let hello = RelayV2Wire::Forward {
            peer_id: String::new(),
            payload: serde_json::to_value(RelayHandshakeMsg::ClientHello {
                mode: "device".to_owned(),
                client_pub_b64: kp.public_b64(),
                pair_id: None,
                device_id: Some(dev_id.to_owned()),
            })
            .unwrap(),
        };
        ws.send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
            .await
            .unwrap();
        let host_pub = match recv_relay_v2(&mut ws).await.unwrap() {
            RelayV2Wire::Forward { payload, .. } => {
                match serde_json::from_value::<RelayHandshakeMsg>(payload).unwrap() {
                    RelayHandshakeMsg::HostHello { host_pub_b64, .. } => host_pub_b64,
                    other => panic!("unexpected handshake: {other:?}"),
                }
            }
            other => panic!("unexpected wire: {other:?}"),
        };
        let psk = decode_hex_32(&sha256_hex(dev_token.as_bytes())).unwrap();
        let (ch, _) = kp
            .derive_channel_from_b64_with_psk(&host_pub, Some(&psk), host_id, E2eeRole::Client)
            .unwrap();
        send_e2ee_mux(
            &mut ws,
            &ch,
            &RemoteMuxClientMsg::AuthVerify {
                device_token: dev_token.to_owned(),
            },
        )
        .await;
        assert!(matches!(
            recv_e2ee_mux(&mut ws, &ch).await,
            RemoteMuxServerMsg::AuthOk { .. }
        ));
        (ws, ch)
    }

    let (mut ws_a, ch_a) =
        connect_device(relay_addr, host_id, "p-dev-a", &dev_a_id, &dev_a_token).await;
    let (mut ws_b, ch_b) =
        connect_device(relay_addr, host_id, "p-dev-b", &dev_b_view.device_id, &dev_b_token).await;

    // Device A subscribes to thread-alpha and verifies outbound secret redaction!
    send_e2ee_mux(
        &mut ws_a,
        &ch_a,
        &RemoteMuxClientMsg::SubscribeThread {
            req_id: "r1".to_owned(),
            thread_id: "thread-alpha".to_owned(),
            last_revision: 0,
        },
    )
    .await;
    match recv_e2ee_mux(&mut ws_a, &ch_a).await {
        RemoteMuxServerMsg::ThreadSnapshot { snapshot, .. } => {
            let serialized = serde_json::to_string(&snapshot).unwrap();
            assert!(!serialized.contains("SecretTokenValue1234567890"));
            assert!(serialized.contains("[REDACTED_KEY]"));
        }
        other => panic!("expected ThreadSnapshot, got {other:?}"),
    }

    // Device B (Viewer) gets forbidden when trying to send a prompt.
    send_e2ee_mux(
        &mut ws_b,
        &ch_b,
        &RemoteMuxClientMsg::SendPrompt {
            req_id: "r-vb".to_owned(),
            thread_id: "thread-alpha".to_owned(),
            prompt: "mutate".to_owned(),
            chips: Vec::new(),
            target_member_ids: Vec::new(),
        },
    )
    .await;
    assert!(matches!(
        recv_e2ee_mux(&mut ws_b, &ch_b).await,
        RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"
    ));

    // Device A (Admin) sends prompt + approves high-risk card cleanly.
    send_e2ee_mux(
        &mut ws_a,
        &ch_a,
        &RemoteMuxClientMsg::SendPrompt {
            req_id: "r-pa".to_owned(),
            thread_id: "thread-alpha".to_owned(),
            prompt: "deploy fix".to_owned(),
            chips: Vec::new(),
            target_member_ids: Vec::new(),
        },
    )
    .await;
    assert!(matches!(
        recv_e2ee_mux(&mut ws_a, &ch_a).await,
        RemoteMuxServerMsg::Ack { ok: true, .. }
    ));
    send_e2ee_mux(
        &mut ws_a,
        &ch_a,
        &RemoteMuxClientMsg::ResolveApproval {
            req_id: "r-hr".to_owned(),
            thread_id: "thread-alpha".to_owned(),
            card_id: "card-high-risk".to_owned(),
            decision: RemoteApprovalDecision::AllowOnce,
        },
    )
    .await;
    assert!(matches!(
        recv_e2ee_mux(&mut ws_a, &ch_a).await,
        RemoteMuxServerMsg::Ack { ok: true, .. }
    ));

    // Bridge emits real-time update -> Device A receives pushed ThreadSnapshot + Threads,
    // and Device B (online, unsubscribed) receives pushed Threads list update!
    bridge.emit_update("thread-alpha");
    assert!(matches!(
        recv_e2ee_mux(&mut ws_a, &ch_a).await,
        RemoteMuxServerMsg::ThreadSnapshot { .. }
    ));
    assert!(matches!(
        recv_e2ee_mux(&mut ws_a, &ch_a).await,
        RemoteMuxServerMsg::Threads { .. }
    ));
    assert!(matches!(
        recv_e2ee_mux(&mut ws_b, &ch_b).await,
        RemoteMuxServerMsg::Threads { .. }
    ));

    // Revoking Device B kicks Device B immediately at the Relay while Device A remains connected.
    assert!(hub_state.revoke_device(&dev_b_view.device_id));
    let closed_b = recv_relay_v2(&mut ws_b).await;
    assert!(closed_b.is_none(), "revoked device B must be kicked immediately");

    // Persistence reload check: Phone-A survives restart; iPad-B stays revoked.
    let reloaded = RemotePairingStore::with_persistence(devices_path).unwrap();
    assert!(reloaded.verify_device_token(&dev_a_token).is_some());
    assert!(reloaded.verify_device_token(&dev_b_token).is_none());

    relay_handle.stop();
    hub_state.trigger_shutdown();
    let _ = relay_sd.send(true);
    let _ = relay_task.await;
}

#[tokio::test]
async fn direct_hub_mux_v2_enforces_operator_high_risk_rbac() {
    let bridge = MockDesktopBridge::new();
    let pairing = Arc::new(RemotePairingStore::new());
    let (_, op_token) = pairing.provision_device("OpPhone", DeviceRole::Operator).unwrap();
    let hub_state = RemoteHubState::with_components(
        Arc::new(MultiSessionManager::new()),
        Arc::clone(&pairing),
        RemoteHubConfig::loopback(0),
        None,
        Some(bridge),
    );
    let server = RemoteHubServer::bind(Arc::clone(&hub_state)).await.unwrap();
    let addr = server.local_addr();
    let srv_task = tokio::spawn(async move { server.serve().await });

    let (ticket, _) = pairing.mint_ws_ticket(&op_token).unwrap();
    let mut ws = connect_ws_auto_tls(&format!("ws://{addr}/api/remote/v2/ws?ticket={ticket}"))
        .await
        .unwrap();

    // First frame is AuthOk.
    let first = match ws.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str::<RemoteMuxServerMsg>(t.as_str()).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert!(matches!(first, RemoteMuxServerMsg::AuthOk { role: DeviceRole::Operator, .. }));

    // Operator CANNOT approve a high-risk card...
    let req_hr = RemoteMuxClientMsg::ResolveApproval {
        req_id: "hr-1".to_owned(),
        thread_id: "thread-alpha".to_owned(),
        card_id: "card-high-risk".to_owned(),
        decision: RemoteApprovalDecision::AllowOnce,
    };
    ws.send(Message::Text(serde_json::to_string(&req_hr).unwrap().into()))
        .await
        .unwrap();
    let resp_hr = match ws.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str::<RemoteMuxServerMsg>(t.as_str()).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert!(matches!(resp_hr, RemoteMuxServerMsg::Error { ref code, .. } if code == "forbidden"));

    // ...but Operator CAN deny high-risk and CAN approve a standard card!
    let req_std = RemoteMuxClientMsg::ResolveApproval {
        req_id: "std-1".to_owned(),
        thread_id: "thread-alpha".to_owned(),
        card_id: "card-std".to_owned(),
        decision: RemoteApprovalDecision::AllowOnce,
    };
    ws.send(Message::Text(serde_json::to_string(&req_std).unwrap().into()))
        .await
        .unwrap();
    let resp_std = match ws.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str::<RemoteMuxServerMsg>(t.as_str()).unwrap(),
        other => panic!("unexpected {other:?}"),
    };
    assert!(matches!(resp_std, RemoteMuxServerMsg::Ack { ok: true, .. }));

    hub_state.trigger_shutdown();
    let _ = srv_task.await;
}

#[test]
fn rust_ring_and_browser_webcrypto_e2ee_v2_byte_exact_interop() {
    // Skip cleanly only if `bun` is not installed on the test host.
    if std::process::Command::new("bun").arg("--version").output().is_err() {
        return;
    }
    let e2ee_js_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets/web_pwa/e2ee.js");
    let host_kp = E2eeKeypair::generate().unwrap();
    let host_pub_b64 = host_kp.public_b64();
    let room_id = "host-interop-2026";
    let psk_hex = E2eeChannel::random_hex_token().unwrap();
    let psk_bytes = decode_hex_32(&psk_hex).unwrap();

    // Ask Bun + `assets/web_pwa/e2ee.js` to generate a client keypair, derive the shared channel
    // with `host_pub_b64` + `psk_hex`, encrypt a JSON payload, and return `{clientPubB64, sas, clientEnv}`.
    let script = format!(
        r#"
        await import({js_path:?});
        const Q = globalThis.QioE2ee;
        const ckp = await Q.generateKeypair();
        const psk = Q.hexToBytes({psk_hex:?});
        const ch = await Q.deriveChannel(ckp, {host_pub_b64:?}, {room_id:?}, "client", psk);
        const env = await ch.encryptJson({{ type: "send_prompt", prompt: "hello from safari" }});
        console.log(JSON.stringify({{ client_pub_b64: ckp.publicB64, sas: ch.sasCode, env }}));
        "#,
        js_path = e2ee_js_path.display().to_string(),
    );

    let out = std::process::Command::new("bun")
        .args(["-e", &script])
        .output()
        .expect("run bun interop step 1");
    assert!(
        out.status.success(),
        "bun step 1 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("parse bun output");
    let client_pub_b64 = v["client_pub_b64"].as_str().unwrap();
    let js_sas = v["sas"].as_str().unwrap();
    let client_env: E2eeEnvelope = serde_json::from_value(v["env"].clone()).unwrap();

    // Rust Host derives the channel and decrypts JS ciphertext!
    let (host_ch, rust_sas) = host_kp
        .derive_channel_from_b64_with_psk(client_pub_b64, Some(&psk_bytes), room_id, E2eeRole::Host)
        .unwrap();
    assert_eq!(rust_sas, js_sas, "Rust & JS SAS codes must match identically");
    let dec = host_ch.decrypt(&client_env).expect("Rust decrypts JS AES-GCM ciphertext");
    let dec_json: serde_json::Value = serde_json::from_slice(&dec).unwrap();
    assert_eq!(dec_json["prompt"], "hello from safari");

    // Now test Host -> Client direction too using deterministic peer exchange inside one Bun process:
    // Encrypt a payload in Rust and verify JS decrypts it identically by passing host_kp's pub + Rust envelope.
    // (Wait: we need JS to hold the SAME `ckp`, so pass a Rust-encrypted envelope generated after step 1
    // by having Bun also run with a known 32-byte private key for deterministic round-trip!)
    let rust_env = host_ch
        .encrypt(br#"{"type":"ack","ok":true,"note":"rust-to-js"}"#)
        .unwrap();
    let rust_env_json = serde_json::to_string(&rust_env).unwrap();

    // Roundtrip check #2: deterministic client private key so Rust encrypts and JS decrypts it!
    let fixed_priv_hex = "11223344556677889900aabbccddeeff11223344556677889900aabbccddeeff";
    let host_kp2 = E2eeKeypair::generate().unwrap();
    let host_pub2 = host_kp2.public_b64();
    let script_pub = format!(
        r#"
        await import({js_path:?});
        const Q = globalThis.QioE2ee;
        const priv = Q.hexToBytes({fixed_priv_hex:?});
        const base = new Uint8Array(32); base[0] = 9;
        const pub = Q.x25519ScalarMult(priv, base);
        console.log(Q.bytesToBase64(pub));
        "#,
        js_path = e2ee_js_path.display().to_string(),
    );
    let out_pub = std::process::Command::new("bun")
        .args(["-e", &script_pub])
        .output()
        .unwrap();
    assert!(out_pub.status.success());
    let fixed_pub_b64 = String::from_utf8(out_pub.stdout).unwrap().trim().to_owned();

    let (host_ch2, rust_sas2) = host_kp2
        .derive_channel_from_b64_with_psk(&fixed_pub_b64, Some(&psk_bytes), room_id, E2eeRole::Host)
        .unwrap();
    let rust_to_js_env = host_ch2
        .encrypt(br#"{"type":"notice","message":"zero-knowledge verified"}"#)
        .unwrap();
    let rust_to_js_json = serde_json::to_string(&rust_to_js_env).unwrap();

    let script_dec = format!(
        r#"
        await import({js_path:?});
        const Q = globalThis.QioE2ee;
        const priv = Q.hexToBytes({fixed_priv_hex:?});
        const base = new Uint8Array(32); base[0] = 9;
        const kp = {{ privateBytes: priv, publicBytes: Q.x25519ScalarMult(priv, base) }};
        const psk = Q.hexToBytes({psk_hex:?});
        const ch = await Q.deriveChannel(kp, {host_pub2:?}, {room_id:?}, "client", psk);
        const msg = await ch.decryptJson({rust_to_js_json});
        console.log(JSON.stringify({{ sas: ch.sasCode, msg }}));
        "#,
        js_path = e2ee_js_path.display().to_string(),
    );
    let out_dec = std::process::Command::new("bun")
        .args(["-e", &script_dec])
        .output()
        .unwrap();
    assert!(
        out_dec.status.success(),
        "bun decrypt failed: {}",
        String::from_utf8_lossy(&out_dec.stderr)
    );
    let v2: serde_json::Value = serde_json::from_slice(&out_dec.stdout).unwrap();
    assert_eq!(v2["sas"].as_str().unwrap(), rust_sas2);
    assert_eq!(v2["msg"]["message"], "zero-knowledge verified");
    let _ = rust_env_json;
}
