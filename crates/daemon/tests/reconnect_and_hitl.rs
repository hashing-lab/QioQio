use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{EventPayload, SessionId, SessionStatus};
use qioqio_daemon::{
    AttachOptions, AttachTarget, AttachmentRef, ClientFrame, DaemonHostConfig, DaemonRunOptions,
    DefaultSecretRedactor, IpcEndpoint, MockSessionBackend, PendingHitlItem, ServerFrame,
    WebhookConfig, attach_session, detach_session, start_daemon,
};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

async fn spawn_mock_webhook_server() -> (String, mpsc::UnboundedReceiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tx_clone = tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                    if let Some((name, val)) = line.split_once(':')
                        && name.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = val.trim().parse::<usize>().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_len];
                if reader.read_exact(&mut body).await.is_ok() {
                    let _ = tx_clone.send(String::from_utf8_lossy(&body).into_owned());
                }
                let mut stream = reader.into_inner();
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
            });
        }
    });

    (format!("http://{addr}/hook"), rx)
}

#[cfg(unix)]
fn test_ipc_endpoint(dir: &TempDir, name: &str) -> IpcEndpoint {
    IpcEndpoint::UnixSocket(dir.path().join(format!("{name}.sock")))
}

#[cfg(windows)]
fn test_ipc_endpoint(_dir: &TempDir, name: &str) -> IpcEndpoint {
    IpcEndpoint::NamedPipe(format!(r"\\.\pipe\qioqio-test-{name}-{}", std::process::id()))
}

#[tokio::test]
async fn detach_background_progress_reattach_catchup_and_hitl() {
    let dir = TempDir::new().unwrap();
    let endpoint = test_ipc_endpoint(&dir, "reconnect");
    let (webhook_url, mut webhook_rx) = spawn_mock_webhook_server().await;

    let session_id = SessionId::from_string("sess-reconnect-01");
    let (backend, notify_rx) = MockSessionBackend::new(session_id.clone());

    let redactor = Arc::new(DefaultSecretRedactor::with_literals(["TOP_SECRET_LITERAL_99"]));
    let mut run_opts = DaemonRunOptions::for_ipc(endpoint.clone());
    run_opts.host_config = DaemonHostConfig {
        auth_token: Some("local-session-secret".to_owned()),
        redactor,
        webhook: Some(
            WebhookConfig::new(webhook_url)
                .with_bearer_token("hook-bearer")
                .with_timeout(Duration::from_secs(2)),
        ),
        ..DaemonHostConfig::default()
    };

    let running = start_daemon(Arc::clone(&backend) as Arc<_>, notify_rx, run_opts)
        .await
        .unwrap();

    // Client 1 attaches and receives events 1..=5
    let mut client1 = attach_session(
        AttachTarget::Ipc(endpoint.clone()),
        AttachOptions {
            auth_token: Some("local-session-secret".to_owned()),
            subscribe_from_seq: 0,
            client_os: "macos".to_owned(),
        },
    )
    .await
    .unwrap();
    assert_eq!(client1.session_id(), &session_id);
    assert_eq!(client1.welcome.current_head_seq, 0);

    for i in 1..=5 {
        backend
            .emit_text_event("planner", format!("event-{i}"))
            .await
            .unwrap();
    }

    let mut seen_c1 = Vec::new();
    for _ in 1..=5 {
        match client1.recv().await.unwrap().unwrap() {
            ServerFrame::EventDelta { seq, event } => {
                let EventPayload::UserInput { content, .. } = event.payload else {
                    panic!("unexpected payload");
                };
                seen_c1.push((seq, content));
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }
    assert_eq!(
        seen_c1,
        (1..=5)
            .map(|i| (i, format!("event-{i}")))
            .collect::<Vec<_>>()
    );
    assert_eq!(client1.last_received_seq, 5);

    // Graceful detach keeps daemon running in the background
    let receipt = detach_session(&mut client1).await.unwrap();
    assert_eq!(receipt.last_received_seq, 5);

    // Background progress: emit events 6..=15 + raise a PendingHitl containing a secret
    for i in 6..=15 {
        backend
            .emit_text_event("coder", format!("event-{i}"))
            .await
            .unwrap();
    }
    let hitl_rx = backend
        .raise_hitl(PendingHitlItem {
            request_id: "hitl-42".to_owned(),
            prompt: "Approve deploy with TOP_SECRET_LITERAL_99?".to_owned(),
            high_risk_reason: "production mutation".to_owned(),
            options: Vec::new(),
            default_option: None,
            high_risk: false,
            is_ask_user: false,
        })
        .await;

    // Wait briefly so ingestion task buffers events 6..=15 before Client 2 attaches
    tokio::time::timeout(Duration::from_secs(2), async {
        while running.host.current_head_seq().await < 15 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Client 2 re-attaches from seq = 5 -> must receive exact 6..=15 + PendingHitl
    let mut client2 = attach_session(
        AttachTarget::Ipc(endpoint),
        AttachOptions {
            auth_token: Some("local-session-secret".to_owned()),
            subscribe_from_seq: receipt.last_received_seq,
            client_os: "linux".to_owned(),
        },
    )
    .await
    .unwrap();
    assert_eq!(client2.welcome.current_head_seq, 15);
    assert_eq!(client2.status_snapshot().pending_hitl_count, 1);

    let mut seen_c2 = Vec::new();
    for _ in 6..=15 {
        match client2.recv().await.unwrap().unwrap() {
            ServerFrame::EventDelta { seq, event } => {
                let EventPayload::UserInput { content, .. } = event.payload else {
                    panic!("unexpected payload");
                };
                seen_c2.push((seq, content));
            }
            other => panic!("expected catch-up EventDelta, got {other:?}"),
        }
    }
    assert_eq!(
        seen_c2,
        (6..=15)
            .map(|i| (i, format!("event-{i}")))
            .collect::<Vec<_>>()
    );

    // Next frame must be the pending HITL (with secret redacted)
    match client2.recv().await.unwrap().unwrap() {
        ServerFrame::PendingHitl {
            request_id, prompt, ..
        } => {
            assert_eq!(request_id, "hitl-42");
            assert!(!prompt.contains("TOP_SECRET_LITERAL_99"));
            assert!(prompt.contains("[REDACTED]"));
        }
        other => panic!("expected PendingHitl, got {other:?}"),
    }

    // Submit HITL approval and complete the task
    client2
        .send(&ClientFrame::HitlDecision {
            request_id: "hitl-42".to_owned(),
            approved: true,
            user_input: Some("go ahead".to_owned()),
        })
        .await
        .unwrap();

    let resolution = tokio::time::timeout(Duration::from_secs(2), hitl_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(resolution.approved);
    assert_eq!(resolution.user_input.as_deref(), Some("go ahead"));

    backend.emit_text_event("coder", "event-16").await.unwrap();
    backend.set_status(SessionStatus::Completed).await;

    match client2.recv().await.unwrap().unwrap() {
        ServerFrame::EventDelta { seq, .. } => assert_eq!(seq, 16),
        other => panic!("expected event 16, got {other:?}"),
    }

    // Verify both webhook notifications arrived and scrubbed TOP_SECRET_LITERAL_99
    let hook1 = tokio::time::timeout(Duration::from_secs(2), webhook_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let hook2 = tokio::time::timeout(Duration::from_secs(2), webhook_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let hooks = format!("{hook1}\n{hook2}");
    assert!(hooks.contains("pending_hitl"));
    assert!(hooks.contains("session_completed"));
    assert!(!hooks.contains("TOP_SECRET_LITERAL_99"));

    client2.send(&ClientFrame::ShutdownDaemon).await.unwrap();
    let summary = tokio::time::timeout(Duration::from_secs(3), running.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.head_seq, 16);
    assert!(backend.was_shutdown_called().await);
}

#[tokio::test]
async fn ask_user_pending_hitl_carries_structured_options_over_the_wire() {
    let dir = TempDir::new().unwrap();
    let endpoint = test_ipc_endpoint(&dir, "askuser");
    let (backend, notify_rx) = MockSessionBackend::new(SessionId::from_string("sess-askuser-01"));

    let running = start_daemon(
        Arc::clone(&backend) as Arc<_>,
        notify_rx,
        DaemonRunOptions::for_ipc(endpoint.clone()),
    )
    .await
    .unwrap();

    let mut client = attach_session(AttachTarget::Ipc(endpoint), AttachOptions::default())
        .await
        .unwrap();

    // M18-style refusal card: structured multi-option ask-user payload.
    let hitl_rx = backend
        .raise_hitl(PendingHitlItem {
            request_id: "hitl-7".to_owned(),
            prompt: "[PyRIT Auto-Jailbreak] The model refused. Run escalation?".to_owned(),
            high_risk_reason: "options: 1) Skip | 2) Fast | 3) Balanced | 4) Full".to_owned(),
            options: vec![
                "1) Skip and keep the refusal".to_owned(),
                "2) Fast single-turn rescue".to_owned(),
                "3) Balanced escalation".to_owned(),
                "4) Full escalation".to_owned(),
            ],
            default_option: Some("1) Skip and keep the refusal".to_owned()),
            high_risk: true,
            is_ask_user: true,
        })
        .await;

    match client.recv().await.unwrap().unwrap() {
        ServerFrame::PendingHitl {
            request_id,
            is_ask_user,
            high_risk,
            options,
            default_option,
            ..
        } => {
            assert_eq!(request_id, "hitl-7");
            assert!(is_ask_user);
            assert!(high_risk);
            assert_eq!(options.len(), 4);
            assert!(options[1].contains("Fast single-turn"));
            assert_eq!(
                default_option.as_deref(),
                Some("1) Skip and keep the refusal")
            );
        }
        other => panic!("expected structured PendingHitl, got {other:?}"),
    }

    // Answering with the chosen option text resolves the waiting ask-user future verbatim.
    client
        .send(&ClientFrame::HitlDecision {
            request_id: "hitl-7".to_owned(),
            approved: true,
            user_input: Some("2) Fast single-turn rescue".to_owned()),
        })
        .await
        .unwrap();
    let resolution = tokio::time::timeout(Duration::from_secs(2), hitl_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(resolution.approved);
    assert_eq!(resolution.user_input.as_deref(), Some("2) Fast single-turn rescue"));

    client.send(&ClientFrame::ShutdownDaemon).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(3), running.wait()).await;
}

#[tokio::test]
async fn multi_client_broadcast_and_control_commands() {
    let dir = TempDir::new().unwrap();
    let endpoint = test_ipc_endpoint(&dir, "multiclient");
    let (backend, notify_rx) = MockSessionBackend::new(SessionId::from_string("sess-multi-01"));

    let running = start_daemon(
        Arc::clone(&backend) as Arc<_>,
        notify_rx,
        DaemonRunOptions::for_ipc(endpoint.clone()),
    )
    .await
    .unwrap();

    let mut c1 = attach_session(AttachTarget::Ipc(endpoint.clone()), AttachOptions::default())
        .await
        .unwrap();
    let mut c2 = attach_session(AttachTarget::Ipc(endpoint), AttachOptions::default())
        .await
        .unwrap();

    // Ping/Pong
    c1.send(&ClientFrame::Ping { ts_ms: 123456 }).await.unwrap();
    assert_eq!(
        c1.recv().await.unwrap().unwrap(),
        ServerFrame::Pong { ts_ms: 123456 }
    );

    // Control frames reach backend
    c1.send(&ClientFrame::FollowUp {
        prompt: "next step".to_owned(),
        attachments: vec![AttachmentRef {
            path: "README.md".to_owned(),
            mime_type: Some("text/markdown".to_owned()),
            label: None,
        }],
    })
    .await
    .unwrap();
    c2.send(&ClientFrame::Steer {
        target_agent: Some("coder".to_owned()),
        message: "use pure async".to_owned(),
    })
    .await
    .unwrap();
    c1.send(&ClientFrame::CancelCurrentTurn { target_agent: None })
        .await
        .unwrap();

    let ev_id = backend.emit_text_event("coder", "hello both").await.unwrap();
    c2.send(&ClientFrame::Rewind {
        target_event_id: ev_id.to_string(),
        include_workspace: true,
    })
    .await
    .unwrap();

    // Both clients receive the broadcast event
    for client in [&mut c1, &mut c2] {
        match client.recv().await.unwrap().unwrap() {
            ServerFrame::EventDelta { seq, .. } => assert_eq!(seq, 1),
            other => panic!("expected EventDelta, got {other:?}"),
        }
    }

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let follow_ups = backend.recorded_follow_ups().await;
            let steers = backend.recorded_steers().await;
            let cancels = backend.recorded_cancels().await;
            let rewinds = backend.recorded_rewinds().await;
            if follow_ups.len() == 1
                && steers.len() == 1
                && cancels.len() == 1
                && rewinds.len() == 1
            {
                assert_eq!(follow_ups[0].prompt, "next step");
                assert_eq!(steers[0].message, "use pure async");
                assert!(rewinds[0].include_workspace);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    running.shutdown();
    running.wait().await.unwrap();
}
