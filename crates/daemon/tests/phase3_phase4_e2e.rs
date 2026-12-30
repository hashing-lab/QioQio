use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use qioqio_core::{AgentId, EventEnvelope, EventPayload, ExecutorKind, SessionId};
use qioqio_daemon::{
    ClientFrame, DaemonHostConfig, DeviceRole, E2eeKeypair, E2eeRelayPeer, E2eeRole,
    LlmTunnelClientPolicy, MockSessionBackend, MultiSessionManager, MuxConnection, MuxRole,
    PairPollOutcome, RelayServer, RemoteHubConfig, RemoteHubServer, RemoteHubState,
    RemoteLlmTunnelBridge, ServerFrame, spawn_local_llm_tunnel_dispatcher,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header};
use tokio_tungstenite::tungstenite::protocol::Message;

async fn http_exchange(addr: SocketAddr, raw_req: &str) -> (u16, String) {
    let mut sock = TcpStream::connect(addr).await.expect("connect tcp");
    sock.write_all(raw_req.as_bytes()).await.unwrap();
    sock.flush().await.unwrap();
    let mut buf = Vec::new();
    sock.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map_or_else(String::new, |(_, b)| b.to_owned());
    (status, body)
}

#[tokio::test]
async fn llm_tunnel_routes_remote_http_to_local_loopback_gateway_and_blocks_non_loopback() {
    // Non-loopback local target must fail closed (anti-SSRF invariant).
    let non_loopback: SocketAddr = "10.0.0.5:8080".parse().unwrap();
    assert!(LlmTunnelClientPolicy::loopback_gateway(non_loopback).is_err());

    // Start a mock local qioqio-gateway on loopback.
    let gw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = gw_listener.accept().await {
            let mut req_buf = [0u8; 1024];
            let n = sock.read(&mut req_buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            assert!(req.contains("GET /v1/models"));
            assert!(
                req.contains(&format!("Host: {gw_addr}\r\n")),
                "expected LlmTunnel to rewrite loopback Host header to {gw_addr}, got:\n{req}"
            );
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 17\r\nConnection: close\r\n\r\n{\"tunnel\":\"live\"}";
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
        }
    });

    // Connect Client <-> Server Mux v2 pair.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (c_rd, c_wr) = tokio::io::split(client_io);
    let (s_rd, s_wr) = tokio::io::split(server_io);

    let (client_mux, client_in) = MuxConnection::start(MuxRole::Client, c_rd, c_wr);
    let (server_mux, _server_in) = MuxConnection::start(MuxRole::Server, s_rd, s_wr);

    let policy = Arc::new(LlmTunnelClientPolicy::loopback_gateway(gw_addr).unwrap());
    let disp_task = spawn_local_llm_tunnel_dispatcher(client_in, policy);

    // Remote side starts ephemeral loopback bridge forwarding over MuxChannelKind::LlmTunnel.
    let remote_bridge = RemoteLlmTunnelBridge::start(server_mux.clone())
        .await
        .expect("start remote llm tunnel bridge");

    let (status, body) = http_exchange(
        remote_bridge.local_addr(),
        "GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body, "{\"tunnel\":\"live\"}");

    remote_bridge.shutdown();
    client_mux.close();
    server_mux.close();
    let _ = tokio::time::timeout(Duration::from_secs(2), gw_task).await;
    let _ = tokio::time::timeout(Duration::from_secs(2), disp_task).await;
}

#[tokio::test]
async fn e2ee_zero_knowledge_relay_transfers_encrypted_frames_end_to_end() {
    let relay = RelayServer::bind("127.0.0.1:0".parse().unwrap())
        .await
        .expect("bind relay");
    let relay_addr = relay.local_addr();
    let shutdown = relay.shutdown_handle();
    let relay_task = tokio::spawn(async move { relay.serve().await });

    let room_id = "room-e2ee-test-01";
    let host_kp = E2eeKeypair::generate().unwrap();
    let mobile_kp = E2eeKeypair::generate().unwrap();
    let host_pub = host_kp.public_b64();
    let mobile_pub = mobile_kp.public_b64();

    let host_ch = host_kp
        .derive_channel_from_b64(&mobile_pub, room_id, E2eeRole::Host)
        .unwrap();
    let mobile_ch = mobile_kp
        .derive_channel_from_b64(&host_pub, room_id, E2eeRole::Client)
        .unwrap();

    let relay_ws = format!("ws://{relay_addr}");
    let mut host_peer = E2eeRelayPeer::connect(&relay_ws, room_id, E2eeRole::Host, host_ch)
        .await
        .expect("host connect relay");
    let mut mobile_peer =
        E2eeRelayPeer::connect(&relay_ws, room_id, E2eeRole::Client, mobile_ch)
            .await
            .expect("mobile connect relay");

    // Host -> Mobile
    host_peer
        .send_encrypted(b"{\"type\":\"pending_hitl\",\"request_id\":\"req-1\"}")
        .await
        .unwrap();
    let got_on_mobile = tokio::time::timeout(Duration::from_secs(3), mobile_peer.recv_decrypted())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        got_on_mobile,
        b"{\"type\":\"pending_hitl\",\"request_id\":\"req-1\"}"
    );

    // Mobile -> Host
    mobile_peer
        .send_encrypted(b"{\"type\":\"hitl_decision\",\"request_id\":\"req-1\",\"approved\":true}")
        .await
        .unwrap();
    let got_on_host = tokio::time::timeout(Duration::from_secs(3), host_peer.recv_decrypted())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        got_on_host,
        b"{\"type\":\"hitl_decision\",\"request_id\":\"req-1\",\"approved\":true}"
    );

    host_peer.close().await;
    mobile_peer.close().await;
    let _ = shutdown.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), relay_task).await;
}

#[tokio::test]
async fn browser_remote_hub_pairing_ticket_cswsh_rbac_redaction_and_kill_switch_e2e() {
    let mgr = Arc::new(MultiSessionManager::new());
    let sid = SessionId::from_string("sess-mobile-e2e");
    let (backend, notify_rx) = MockSessionBackend::new(sid.clone());
    let backend_ref = Arc::clone(&backend);
    mgr.register_session(backend, notify_rx, DaemonHostConfig::default())
        .await
        .unwrap();

    let state = RemoteHubState::new(mgr, RemoteHubConfig::loopback(0), None);
    let server = RemoteHubServer::bind(Arc::clone(&state)).await.unwrap();
    let addr = server.local_addr();
    let hub_task = tokio::spawn(async move { server.serve().await });

    // 1. Embedded PWA & manifest served cleanly
    let (st, html) = http_exchange(
        addr,
        &format!("GET / HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert_eq!(st, 200);
    assert!(html.contains("QioQio Companion"));

    let (st, manifest) = http_exchange(
        addr,
        &format!("GET /manifest.webmanifest HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert_eq!(st, 200);
    assert!(manifest.contains("\"standalone\""));

    // 2. QR Pairing flow: host starts challenge -> browser claims -> host approves Viewer -> one-time poll
    let ch = state.pairing.start_pairing().unwrap();
    let claim_body = serde_json::json!({
        "pair_id": ch.pair_id,
        "device_name": "iPhone Safari",
        "requested_role": "viewer"
    })
    .to_string();
    let (st, claim_resp) = http_exchange(
        addr,
        &format!(
            "POST /api/remote/pair/claim HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            claim_body.len(),
            claim_body
        ),
    )
    .await;
    assert_eq!(st, 200);
    let claim_json: serde_json::Value = serde_json::from_str(&claim_resp).unwrap();
    let poll_secret = claim_json["poll_secret"].as_str().unwrap().to_owned();
    assert_eq!(claim_json["confirm_code"].as_str().unwrap(), ch.confirm_code);

    // Approve as read-only Viewer
    state
        .pairing
        .approve_pairing(&ch.pair_id, DeviceRole::Viewer)
        .unwrap();

    let (st, poll_resp) = http_exchange(
        addr,
        &format!(
            "GET /api/remote/pair/poll?pair_id={}&poll_secret={} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n",
            ch.pair_id, poll_secret
        ),
    )
    .await;
    assert_eq!(st, 200);
    let poll_outcome: PairPollOutcome = serde_json::from_str(&poll_resp).unwrap();
    let PairPollOutcome::Approved {
        device_token: viewer_token,
        role,
        ..
    } = poll_outcome
    else {
        panic!("expected Approved outcome, got {poll_outcome:?}");
    };
    assert_eq!(role, DeviceRole::Viewer);

    // Second poll MUST NOT re-issue the device_token (one-time invariant!)
    let (_, poll2_resp) = http_exchange(
        addr,
        &format!(
            "GET /api/remote/pair/poll?pair_id={}&poll_secret={} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n",
            ch.pair_id, poll_secret
        ),
    )
    .await;
    assert!(!poll2_resp.contains(&viewer_token));

    // 3. Session list requires Bearer device_token
    let (st_unauth, _) = http_exchange(
        addr,
        &format!("GET /api/remote/sessions HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert_eq!(st_unauth, 401);

    let (st_auth, sess_body) = http_exchange(
        addr,
        &format!(
            "GET /api/remote/sessions HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {viewer_token}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(st_auth, 200);
    assert!(sess_body.contains("sess-mobile-e2e"));

    // 4. Mint single-use 30s WS ticket for Viewer
    let (st_t, ticket_body) = http_exchange(
        addr,
        &format!(
            "POST /api/remote/ws-ticket HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {viewer_token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(st_t, 200);
    let viewer_ticket = serde_json::from_str::<serde_json::Value>(&ticket_body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();

    // 5. Cross-Site WebSocket Hijacking (CSWSH) check: evil Origin MUST be rejected with 403
    let ws_url = format!("ws://{addr}/api/remote/sessions/sess-mobile-e2e/ws?ticket={viewer_ticket}");
    let mut bad_req = ws_url.as_str().into_client_request().unwrap();
    bad_req.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://evil-attacker.example"),
    );
    assert!(connect_async(bad_req).await.is_err());

    // 6. Valid same-origin WS upgrade succeeds and consumes the single-use ticket
    let mut good_req = ws_url.as_str().into_client_request().unwrap();
    good_req.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_str(&format!("http://{addr}")).unwrap(),
    );
    let (mut viewer_ws, _) = connect_async(good_req).await.expect("viewer ws connect");

    // Reusing the burned ticket MUST fail
    assert!(connect_async(ws_url.as_str()).await.is_err());

    // Complete Hello handshake
    let hello = serde_json::to_string(&ClientFrame::Hello {
        protocol_version: 1,
        auth_token: None,
        client_os: "ios_safari".to_owned(),
        subscribe_from_seq: 0,
    })
    .unwrap();
    viewer_ws.send(Message::Text(hello.into())).await.unwrap();
    let welcome_msg = viewer_ws.next().await.unwrap().unwrap();
    assert!(welcome_msg.to_text().unwrap().contains("\"welcome\""));

    // Viewer attempts FollowUp -> RBAC MUST reject without reaching backend!
    let forbidden_fu = serde_json::to_string(&ClientFrame::FollowUp {
        prompt: "viewer should not mutate".to_owned(),
        attachments: vec![],
    })
    .unwrap();
    viewer_ws
        .send(Message::Text(forbidden_fu.into()))
        .await
        .unwrap();

    // Push a secret-bearing event -> Viewer MUST receive redacted text AND the queued RBAC error
    backend_ref
        .emit_event(EventEnvelope::new(
            None,
            AgentId::from("assistant"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "leak check sk-ant-api03-TOPSECRETVALUE9876543210".to_owned(),
                metadata: Default::default(),
            },
        ))
        .await
        .unwrap();
    let mut saw_forbidden = false;
    let mut saw_redacted_event = false;
    for _ in 0..4 {
        if let Ok(Some(Ok(Message::Text(txt)))) =
            tokio::time::timeout(Duration::from_secs(2), viewer_ws.next()).await
        {
            assert!(
                !txt.contains("TOPSECRETVALUE9876543210"),
                "remote hub MUST redact secrets: {txt}"
            );
            if let Ok(ServerFrame::Error { code, .. }) = serde_json::from_str(txt.as_str())
                && code == "forbidden"
            {
                saw_forbidden = true;
            }
            if txt.contains("leak check") {
                saw_redacted_event = true;
            }
            if saw_forbidden && saw_redacted_event {
                break;
            }
        }
    }
    assert!(saw_forbidden, "Viewer FollowUp must yield RBAC forbidden error");
    assert!(saw_redacted_event, "Viewer must receive redacted live EventDelta");
    assert!(backend_ref.recorded_follow_ups().await.is_empty());

    // 7. Operator device CAN send FollowUp -> reaches backend; then Kill Switch disconnects it!
    let (_, op_token) = state
        .pairing
        .provision_device("Work iPad", DeviceRole::Operator)
        .unwrap();
    let (op_ticket, _) = state.pairing.mint_ws_ticket(&op_token).unwrap();
    let op_url = format!("ws://{addr}/api/remote/sessions/sess-mobile-e2e/ws?ticket={op_ticket}");
    let (mut op_ws, _) = connect_async(&op_url).await.expect("operator ws connect");
    op_ws
        .send(Message::Text(
            serde_json::to_string(&ClientFrame::Hello {
                protocol_version: 1,
                auth_token: None,
                client_os: "ipad".to_owned(),
                subscribe_from_seq: 0,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    let _ = op_ws.next().await;

    op_ws
        .send(Message::Text(
            serde_json::to_string(&ClientFrame::FollowUp {
                prompt: "operator steer from phone".to_owned(),
                attachments: vec![],
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();

    let mut reached_backend = false;
    for _ in 0..40 {
        if backend_ref
            .recorded_follow_ups()
            .await
            .iter()
            .any(|f| f.prompt == "operator steer from phone")
        {
            reached_backend = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(reached_backend, "Operator FollowUp must reach session backend");

    // 8. Emergency Kill Switch revokes all devices and forces immediate socket teardown!
    let revoked = state.trigger_kill_switch();
    assert_eq!(revoked, 2);
    assert!(state.pairing.verify_device_token(&op_token).is_none());
    let disconnected = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(item) = op_ws.next().await {
            if matches!(item, Ok(Message::Close(_)) | Err(_)) {
                return true;
            }
        }
        true
    })
    .await
    .unwrap_or(false);
    assert!(disconnected, "kill switch must close active WS promptly");

    state.trigger_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), hub_task).await;
}

#[tokio::test]
async fn daemon_attach_delivers_blackboard_mutation_and_non_destructive_steer() {
    use qioqio_core::{BlackboardLayer, BlackboardOp, EventPayload, SessionId};
    use qioqio_daemon::{DaemonClient, DaemonHostConfig, DaemonSessionHost, MockSessionBackend, ServerFrame, serve_connection};

    let (backend, notifications) = MockSessionBackend::new(SessionId::from_string("sess-research-sym"));
    let host = DaemonSessionHost::start(
        backend.clone(),
        notifications,
        DaemonHostConfig::default(),
    );

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (server_r, server_w) = tokio::io::split(server_io);
    let (client_r, client_w) = tokio::io::split(client_io);

    let serve_task = tokio::spawn(serve_connection(host.clone(), server_r, server_w));
    let mut client = DaemonClient::from_stream(client_r, client_w);
    let welcome = client
        .handshake(None, "linux".to_owned(), 0)
        .await
        .expect("handshake");
    assert_eq!(welcome.session_id.as_str(), "sess-research-sym");

    // 1. Emit BlackboardMutation on the backend and verify remote client receives it cleanly.
    backend
        .emit_blackboard_mutation(
            "worker",
            BlackboardOp::Write,
            "research/meta",
            BlackboardLayer::Core,
        )
        .await
        .expect("emit blackboard mutation");

    let frame = tokio::time::timeout(Duration::from_secs(2), client.recv())
        .await
        .expect("timeout")
        .expect("recv")
        .expect("some frame");
    match frame {
        ServerFrame::EventDelta { seq, event } => {
            assert_eq!(seq, 1);
            match event.payload {
                EventPayload::BlackboardMutation { op, key, layer, .. } => {
                    assert_eq!(op, BlackboardOp::Write);
                    assert_eq!(key, "research/meta");
                    assert_eq!(layer, BlackboardLayer::Core);
                }
                other => panic!("expected BlackboardMutation payload, got {other:?}"),
            }
        }
        other => panic!("expected EventDelta, got {other:?}"),
    }

    // 2. Send ClientFrame::Steer and verify backend records steer without cancelling turn.
    client
        .send(&ClientFrame::Steer {
            target_agent: None,
            message: "Compare official benchmark numbers".to_owned(),
        })
        .await
        .expect("send steer");
    client.send(&ClientFrame::Ping { ts_ms: 42 }).await.expect("ping");
    let pong = tokio::time::timeout(Duration::from_secs(2), client.recv())
        .await
        .expect("pong timeout")
        .expect("pong recv");
    assert!(matches!(pong, Some(ServerFrame::Pong { ts_ms: 42 })));

    let steers = backend.recorded_steers().await;
    assert_eq!(steers.len(), 1);
    assert_eq!(steers[0].message, "Compare official benchmark numbers");
    assert!(backend.recorded_cancels().await.is_empty(), "steer must be non-destructive");

    let _ = client.close_gracefully().await;
    host.trigger_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), serve_task).await;
}
