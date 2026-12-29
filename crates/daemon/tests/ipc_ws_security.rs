use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{
    AgentId, EventEnvelope, EventId, EventPayload, ExecutorKind, FinishReason, SessionId,
    SessionStatus, TokenUsage, ToolCallId, ToolOutput,
};
use qioqio_daemon::{
    AttachOptions, AttachTarget, DaemonError, DaemonHostConfig, DaemonRunOptions,
    DefaultSecretRedactor, OutboundRedactor, ServerFrame, SessionStatusSnapshot, WsServerConfig,
    attach_session, detach_session, format_windows_pipe_name, resolve_unix_socket_path,
    start_daemon, validate_ws_bind_security,
};
use tempfile::TempDir;

#[cfg(unix)]
#[tokio::test]
async fn unix_ipc_socket_0600_and_stale_cleanup() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use qioqio_daemon::{IpcEndpoint, IpcListener};
    use tokio::net::UnixListener;

    let dir = TempDir::new().unwrap();
    let sock_path = resolve_unix_socket_path(
        "sess-unix-01",
        Some(dir.path().to_str().unwrap()),
        None,
    )
    .unwrap();
    let endpoint = IpcEndpoint::UnixSocket(sock_path.clone());

    // Create a stale socket file (bound and immediately dropped)
    fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    {
        let _stale = UnixListener::bind(&sock_path).unwrap();
    }
    assert!(sock_path.exists());

    // Binding IpcListener must probe, clean up the stale socket, and enforce 0600
    let listener = IpcListener::bind(&endpoint).await.unwrap();
    let mode = fs::symlink_metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // Binding a second active listener on the same live socket must fail with AddressInUse
    match IpcListener::bind(&endpoint).await {
        Err(DaemonError::AddressInUse(_)) => {}
        Err(other) => panic!("expected AddressInUse, got {other:?}"),
        Ok(_) => panic!("expected AddressInUse when socket is live"),
    }

    drop(listener);
    assert!(!sock_path.exists());
}

#[test]
fn windows_named_pipe_path_formatting() {
    let pipe = format_windows_pipe_name("Alice Smith", "sess-win-01").unwrap();
    assert_eq!(pipe, r"\\.\pipe\qioqio-Alice_Smith-sess-win-01");

    assert!(format_windows_pipe_name("../evil", "sess").is_err());
    assert!(format_windows_pipe_name("alice", "bad/path").is_err());
}

#[test]
fn ws_non_loopback_fail_closed_policy() {
    let non_loopback: SocketAddr = "0.0.0.0:8443".parse().unwrap();

    // Missing token -> rejected
    let no_token = WsServerConfig {
        bind_addr: non_loopback,
        auth_token: None,
        ..WsServerConfig::loopback(0, None)
    };
    assert!(matches!(
        validate_ws_bind_security(&no_token),
        Err(DaemonError::InsecureConfig(_))
    ));

    // Short token (< 32 chars) -> rejected
    let short_token = WsServerConfig::remote(non_loopback, "too-short-token");
    assert!(matches!(
        validate_ws_bind_security(&short_token),
        Err(DaemonError::InsecureConfig(_))
    ));

    // 32+ chars but low entropy (< 8 distinct chars) -> rejected
    let low_entropy = WsServerConfig::remote(non_loopback, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(matches!(
        validate_ws_bind_security(&low_entropy),
        Err(DaemonError::InsecureConfig(_))
    ));

    // Strong 32+ char high-entropy token -> accepted
    let strong = WsServerConfig::remote(
        non_loopback,
        "Q9x#mK2pL8vR4tW7zN1bC6yF3hJ5dG0s",
    );
    validate_ws_bind_security(&strong).unwrap();
}

#[tokio::test]
async fn ws_wrong_token_rejected_rate_limited_and_valid_token_succeeds() {
    let strong_token = "Q9x#mK2pL8vR4tW7zN1bC6yF3hJ5dG0s".to_owned();
    let (backend, notify_rx) =
        qioqio_daemon::MockSessionBackend::new(SessionId::from_string("sess-ws-01"));

    let mut ws_cfg = WsServerConfig::loopback(0, Some(strong_token.clone()));
    ws_cfg.max_failed_handshakes = 3;
    ws_cfg.rate_limit_window = Duration::from_secs(60);

    let mut run_opts = DaemonRunOptions::for_ws(ws_cfg);
    run_opts.host_config = DaemonHostConfig {
        auth_token: Some(strong_token.clone()),
        ..DaemonHostConfig::default()
    };

    let running = start_daemon(Arc::clone(&backend) as Arc<_>, notify_rx, run_opts)
        .await
        .unwrap();
    let addr = running.ws_local_addr.unwrap();
    let url = format!("ws://{addr}");

    // 3 wrong-token handshakes must fail with Unauthorized
    for _ in 0..3 {
        let err = attach_session(
            AttachTarget::WebSocket { url: url.clone() },
            AttachOptions {
                auth_token: Some("wrong-token-attempt".to_owned()),
                ..AttachOptions::default()
            },
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, DaemonError::Unauthorized(_)), "got {err:?}");
    }

    // 4th handshake from same IP must hit RateLimited (429)
    let limited = attach_session(
        AttachTarget::WebSocket { url: url.clone() },
        AttachOptions {
            auth_token: Some(strong_token.clone()),
            ..AttachOptions::default()
        },
    )
    .await
    .err()
    .unwrap();
    assert!(
        matches!(limited, DaemonError::RateLimited(_)),
        "expected RateLimited, got {limited:?}"
    );

    running.shutdown();
    running.wait().await.unwrap();

    // Clean server accepts valid Bearer token and streams EventDelta
    let (backend2, notify_rx2) =
        qioqio_daemon::MockSessionBackend::new(SessionId::from_string("sess-ws-02"));
    let ws_cfg2 = WsServerConfig::loopback(0, Some(strong_token.clone()));
    let mut run_opts2 = DaemonRunOptions::for_ws(ws_cfg2);
    run_opts2.host_config = DaemonHostConfig {
        auth_token: Some(strong_token.clone()),
        ..DaemonHostConfig::default()
    };
    let running2 = start_daemon(Arc::clone(&backend2) as Arc<_>, notify_rx2, run_opts2)
        .await
        .unwrap();
    let url2 = format!("ws://{}", running2.ws_local_addr.unwrap());

    let mut session = attach_session(
        AttachTarget::WebSocket { url: url2 },
        AttachOptions {
            auth_token: Some(strong_token),
            ..AttachOptions::default()
        },
    )
    .await
    .unwrap();

    backend2.emit_text_event("planner", "ws-ok").await.unwrap();
    match session.recv().await.unwrap().unwrap() {
        ServerFrame::EventDelta { seq, .. } => assert_eq!(seq, 1),
        other => panic!("expected EventDelta, got {other:?}"),
    }

    detach_session(&mut session).await.unwrap();
    running2.shutdown();
    running2.wait().await.unwrap();
}

#[test]
fn outbound_redactor_blocks_secrets_in_all_server_frames() {
    let custom_secret = "CUSTOM_RUNTIME_SECRET_XYZ123";
    let redactor = DefaultSecretRedactor::with_literals([custom_secret]);

    let openai_key = "sk-proj-abc123def456ghi789jkl012";
    let gh_token = "ghp_1234567890abcdefghijklmnopqr";
    let aws_key = "AKIAIOSFODNN7EXAMPLE";
    let bearer = "Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9";
    let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIBOgIBAAJBAKJ\n-----END RSA PRIVATE KEY-----";

    let frames = vec![
        ServerFrame::Welcome {
            session_id: SessionId::from_string("s1"),
            server_os: "linux".to_owned(),
            current_head_seq: 1,
            status_snapshot: SessionStatusSnapshot {
                status: SessionStatus::Active,
                head_event_id: Some(EventId::from("e1")),
                current_seq: 1,
                pending_hitl_count: 0,
                attached_clients: 1,
                active_agent: None,
                summary: Some(format!("leaked {openai_key} and {custom_secret}")),
                compaction_capability: qioqio_daemon::SessionCapability::Unknown,
                active_context_tokens_est: None,
                last_input_tokens: None,
                last_turn_input_tokens: None,
                context_limit_tokens: None,
            },
        },
        ServerFrame::EventDelta {
            seq: 1,
            event: EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::ModelResponse {
                    model: "m".to_owned(),
                    content: format!("token={gh_token} {bearer}"),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    reasoning_content: None,
                    opaque_state: None,
                },
            ),
        },
        ServerFrame::EventDelta {
            seq: 2,
            event: EventEnvelope::new(
                None,
                AgentId::from_string("a1"),
                ExecutorKind::Native,
                EventPayload::ToolResult {
                    call_id: ToolCallId::new(),
                    tool_name: "bash".to_owned(),
                    output: ToolOutput::ok(format!("aws={aws_key}\n{pem}")),
                    duration_ms: 5,
                },
            ),
        },
        ServerFrame::PendingHitl {
            request_id: "r1".to_owned(),
            prompt: format!("api_key={openai_key}"),
            high_risk_reason: custom_secret.to_owned(),
            options: Vec::new(),
            default_option: None,
            high_risk: false,
            is_ask_user: false,
        },
        ServerFrame::ActionableAlert {
            kind: "warn".to_owned(),
            message: format!("saw {gh_token}"),
            options: vec![format!("use {aws_key}")],
        },
        ServerFrame::Error {
            code: "err".to_owned(),
            message: format!("{bearer} {pem}"),
        },
    ];

    for frame in frames {
        let scrubbed = redactor.redact_server_frame(&frame).unwrap();
        let serialized = serde_json::to_string(&scrubbed).unwrap();
        for forbidden in [
            openai_key,
            gh_token,
            aws_key,
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            "MIIBOgIBAAJBAKJ",
            custom_secret,
        ] {
            assert!(
                !serialized.contains(forbidden),
                "secret '{forbidden}' leaked in serialized frame: {serialized}"
            );
        }
    }
}
