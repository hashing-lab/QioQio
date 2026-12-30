use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use qioqio_core::SessionId;
use qioqio_daemon::{
    AttachOptions, ClientFrame, DaemonClient, DaemonHostConfig, DefaultSecretRedactor,
    MUX_MAX_BANNER_BYTES, MockSessionBackend, MuxChannelKind, MuxConnection, MuxOpenMetadata,
    MuxRole, PtyFrame, PtyOpenRequest, RemoteControlRequest, RemoteControlResponse,
    RemoteDesktopSessionSpec, RemotePath, ServerFrame, cleanup_old_server_versions,
    read_mux_preamble,
};
use qioqio_remote_server::server::RemoteServerState;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

fn remote_server_bin() -> &'static str {
    env!("CARGO_BIN_EXE_qioqio-remote-server")
}

async fn send_control(
    mux: &MuxConnection,
    req: RemoteControlRequest,
) -> RemoteControlResponse {
    let mut stream = mux
        .open_stream(MuxChannelKind::Control, MuxOpenMetadata::default())
        .await
        .expect("open control stream");
    stream.write_json_line(&req).await.unwrap();
    stream.shutdown().await.unwrap();
    let mut reader = BufReader::new(stream.into_async_io());
    let mut line = String::new();
    let n = reader.read_line(&mut line).await.unwrap();
    assert!(n > 0, "expected control response line");
    serde_json::from_str(line.trim()).unwrap()
}

#[tokio::test]
async fn proxy_auto_spawns_persistent_serve_survives_disconnect_and_reconnects_to_same_pid() {
    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let instance = format!("test-{}", std::process::id());

    // Create sample files (including a secret that must be redacted) and a real Git repo.
    std::fs::write(
        ws.path().join("notes.txt"),
        "hello remote\nAPI_KEY=sk-ant-api03-SUPERSECRETKEYVALUE1234567890\n",
    )
    .unwrap();
    let _ = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(ws.path())
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@qioqio.local"])
        .current_dir(ws.path())
        .status();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(ws.path())
        .status();
    let _ = std::process::Command::new("git")
        .args(["add", "notes.txt"])
        .current_dir(ws.path())
        .status();
    let _ = std::process::Command::new("git")
        .args(["commit", "-q", "-m", "init"])
        .current_dir(ws.path())
        .status();
    std::fs::write(
        ws.path().join("notes.txt"),
        "hello remote modified\nAPI_KEY=sk-ant-api03-SUPERSECRETKEYVALUE1234567890\n",
    )
    .unwrap();

    // 1) Launch proxy #1 -> should auto-spawn detached persistent `serve`.
    let nonce1 = "nonce_first_conn_01";
    let mut proxy1 = Command::new(remote_server_bin())
        .args(["proxy", "--instance", &instance, "--nonce", nonce1, "--idle-timeout-secs", "60"])
        .env("QIOQIO_HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn proxy #1");
    let stdin1 = proxy1.stdin.take().unwrap();
    let mut stdout1 = proxy1.stdout.take().unwrap();

    read_mux_preamble(&mut stdout1, nonce1, MUX_MAX_BANNER_BYTES)
        .await
        .expect("proxy #1 mux preamble");
    let (mux1, _in1) = MuxConnection::start(MuxRole::Client, stdout1, stdin1);

    let RemoteControlResponse::HostInfo { info: info1 } =
        send_control(&mux1, RemoteControlRequest::HostInfo).await
    else {
        panic!("expected HostInfo from proxy #1");
    };
    let persistent_pid = info1.pid;
    assert_ne!(persistent_pid, std::process::id());
    assert_eq!(info1.instance_id, instance);

    // ListDir + ReadFileRange (verifying secret redaction!)
    let RemoteControlResponse::ListDir { entries, .. } = send_control(
        &mux1,
        RemoteControlRequest::ListDir {
            path: Some(RemotePath::from(ws.path().display().to_string())),
            include_hidden: false,
        },
    )
    .await
    else {
        panic!("expected ListDir");
    };
    assert!(entries.iter().any(|e| e.name == "notes.txt"));

    let RemoteControlResponse::ReadFileRange { content, .. } = send_control(
        &mux1,
        RemoteControlRequest::ReadFileRange {
            path: RemotePath::from(ws.path().join("notes.txt").display().to_string()),
            offset: 0,
            max_bytes: 4096,
        },
    )
    .await
    else {
        panic!("expected ReadFileRange");
    };
    assert!(content.contains("hello remote modified"));
    assert!(
        !content.contains("SUPERSECRETKEYVALUE1234567890"),
        "outbound redactor must scrub secrets: {content}"
    );

    // GitStatus + GitDiff (verifying diff redaction too)
    let RemoteControlResponse::GitStatus { status } = send_control(
        &mux1,
        RemoteControlRequest::GitStatus {
            workdir: RemotePath::from(ws.path().display().to_string()),
        },
    )
    .await
    else {
        panic!("expected GitStatus");
    };
    assert!(status.is_git_repo);
    assert!(status.unstaged.iter().any(|f| f.path == "notes.txt"));

    let RemoteControlResponse::GitDiff { diff, .. } = send_control(
        &mux1,
        RemoteControlRequest::GitDiff {
            workdir: RemotePath::from(ws.path().display().to_string()),
            path: Some("notes.txt".to_owned()),
            staged: false,
            max_bytes: None,
        },
    )
    .await
    else {
        panic!("expected GitDiff");
    };
    assert!(diff.contains("+hello remote modified"));
    assert!(!diff.contains("SUPERSECRETKEYVALUE1234567890"));

    // Remote PTY stream test
    let pty_stream = mux1
        .open_stream(
            MuxChannelKind::Pty,
            MuxOpenMetadata {
                pty: Some(PtyOpenRequest {
                    cwd: RemotePath::from(ws.path().display().to_string()),
                    cols: 80,
                    rows: 24,
                    shell: None,
                }),
                ..MuxOpenMetadata::default()
            },
        )
        .await
        .expect("open remote PTY");
    let pty_io = pty_stream.into_async_io();
    let (pty_rd, mut pty_wr) = tokio::io::split(pty_io);
    let mut pty_lines = BufReader::new(pty_rd).lines();
    let cmd_b64 = base64::engine::general_purpose::STANDARD.encode("echo QIOQIO_PTY_OK\nexit\n");
    let frame_json = serde_json::to_string(&PtyFrame::Input { data_b64: cmd_b64 }).unwrap();
    pty_wr.write_all(format!("{frame_json}\n").as_bytes()).await.unwrap();
    pty_wr.flush().await.unwrap();

    let mut captured_pty = String::new();
    let pty_ok = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(Some(line)) = pty_lines.next_line().await {
            if let Ok(PtyFrame::Output { data_b64 }) = serde_json::from_str::<PtyFrame>(&line)
                && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data_b64)
            {
                captured_pty.push_str(&String::from_utf8_lossy(&bytes));
                if captured_pty.contains("QIOQIO_PTY_OK") {
                    return true;
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(pty_ok, "expected remote PTY output, got: {captured_pty:?}");

    // 2) Simulate abrupt SSH drop by killing proxy #1.
    mux1.close();
    let _ = proxy1.kill().await;
    let _ = proxy1.wait().await;

    // 3) Launch proxy #2 -> must attach to the EXACT SAME persistent background server PID!
    let nonce2 = "nonce_second_conn_02";
    let mut proxy2 = Command::new(remote_server_bin())
        .args(["proxy", "--instance", &instance, "--nonce", nonce2, "--idle-timeout-secs", "60"])
        .env("QIOQIO_HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn proxy #2");
    let stdin2 = proxy2.stdin.take().unwrap();
    let mut stdout2 = proxy2.stdout.take().unwrap();

    read_mux_preamble(&mut stdout2, nonce2, MUX_MAX_BANNER_BYTES)
        .await
        .expect("proxy #2 mux preamble");
    let (mux2, _in2) = MuxConnection::start(MuxRole::Client, stdout2, stdin2);

    let RemoteControlResponse::Pong { server_pid, .. } =
        send_control(&mux2, RemoteControlRequest::Ping { ts_ms: 42 }).await
    else {
        panic!("expected Pong from proxy #2");
    };
    assert_eq!(
        server_pid, persistent_pid,
        "persistent remote server PID must survive SSH proxy disconnect"
    );

    // 4) Cleanly shut down persistent server so no orphan process remains after test.
    let resp = send_control(&mux2, RemoteControlRequest::ShutdownServer).await;
    assert_eq!(resp, RemoteControlResponse::ShuttingDown);
    mux2.close();
    let _ = tokio::time::timeout(Duration::from_secs(3), proxy2.wait()).await;
}

#[tokio::test]
async fn in_process_session_attach_over_mux_v2_streams_events() {
    let tmp = tempfile::tempdir().unwrap();
    let (state, _shutdown_rx) = RemoteServerState::new(
        "mem-test".to_owned(),
        tmp.path().to_path_buf(),
        Arc::new(DefaultSecretRedactor::new()),
    );
    let sid = SessionId::from("sess-mux-e2e");
    let (backend, notify_rx) = MockSessionBackend::new(sid.clone());
    let backend_ref = Arc::clone(&backend);
    state
        .sessions
        .register_in_process(
            RemotePath::from(tmp.path().display().to_string()),
            backend,
            notify_rx,
            DaemonHostConfig::default(),
        )
        .await
        .unwrap();

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (c_rd, c_wr) = tokio::io::split(client_io);
    let (s_rd, s_wr) = tokio::io::split(server_io);

    let server_task = tokio::spawn(Arc::clone(&state).handle_mux_connection(s_rd, s_wr));
    let (mux, _incoming) = MuxConnection::start(MuxRole::Client, c_rd, c_wr);

    let sess_stream = mux
        .open_stream(
            MuxChannelKind::Session,
            MuxOpenMetadata {
                session_id: Some("sess-mux-e2e".to_owned()),
                ..MuxOpenMetadata::default()
            },
        )
        .await
        .unwrap();
    let (rd, wr) = tokio::io::split(sess_stream.into_async_io());
    let mut client = DaemonClient::from_stream(rd, wr);
    let opts = AttachOptions::default();
    let welcome = client
        .handshake(opts.auth_token, opts.client_os, opts.subscribe_from_seq)
        .await
        .unwrap();
    assert_eq!(welcome.session_id, sid);

    client
        .send(&ClientFrame::FollowUp {
            prompt: "ping via mux v2".to_owned(),
            attachments: Vec::new(),
        })
        .await
        .unwrap();

    // Verify client -> server delivery across Mux v2 Session channel.
    let mut delivered = false;
    for _ in 0..40 {
        if backend_ref
            .recorded_follow_ups()
            .await
            .iter()
            .any(|f| f.prompt == "ping via mux v2")
        {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(delivered, "expected FollowUp recorded by remote session backend");

    // Verify server -> client live push across Mux v2 Session channel.
    backend_ref.emit_alert("mux_ok", "live push over mux v2", vec![]);
    let frame = tokio::time::timeout(Duration::from_secs(2), client.recv())
        .await
        .expect("timed out waiting for ActionableAlert")
        .unwrap();
    assert!(
        matches!(
            frame,
            Some(ServerFrame::ActionableAlert { ref kind, .. }) if kind == "mux_ok"
        ),
        "expected ActionableAlert over Mux v2 Session stream, got {frame:?}"
    );

    let _ = client.close_gracefully().await;
    mux.close();
    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
}

#[test]
fn cleanup_old_server_versions_preserves_current_and_lru() {
    let root = tempfile::tempdir().unwrap();
    for name in ["v0.7.0-aaaa1111", "v0.7.5-bbbb2222", "v0.8.0-cccc3333", "v0.8.1-dddd4444"] {
        std::fs::create_dir_all(root.path().join(name)).unwrap();
        std::thread::sleep(Duration::from_millis(15));
    }
    let removed = cleanup_old_server_versions(root.path(), Some("v0.8.1-dddd4444"), 2);
    assert_eq!(removed, 2);
    assert!(root.path().join("v0.8.1-dddd4444").is_dir());
    assert!(root.path().join("v0.8.0-cccc3333").is_dir());
    assert!(!root.path().join("v0.7.0-aaaa1111").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn desktop_session_stream_spawns_remote_harness_and_rewrites_llm_tunnel_env() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("work");
    std::fs::create_dir_all(&ws).unwrap();

    // Fake qioqio-harness binary echoing the received OPENAI_BASE_URL + workdir and LocalDone.
    let fake_harness = tmp.path().join("fake-qioqio-harness");
    std::fs::write(
        &fake_harness,
        "#!/bin/sh\nread -r line\nprintf '{\"type\":\"assistant_delta\",\"delta\":\"url=%s\"}\\n' \"$OPENAI_BASE_URL\"\nprintf '{\"type\":\"local_done\"}\\n'\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&fake_harness).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_harness, perms).unwrap();

    let home = tempfile::tempdir().unwrap();
    let instance = format!("test-ds-{}", std::process::id());
    let nonce = "nonce_desktop_stdio_01";
    let mut proxy = Command::new(remote_server_bin())
        .args(["proxy", "--instance", &instance, "--nonce", nonce, "--idle-timeout-secs", "30"])
        .env("QIOQIO_HOME", home.path())
        .env("QIOQIO_HARNESS_BIN", &fake_harness)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn proxy for desktop session test");
    let stdin = proxy.stdin.take().unwrap();
    let mut stdout = proxy.stdout.take().unwrap();
    read_mux_preamble(&mut stdout, nonce, MUX_MAX_BANNER_BYTES)
        .await
        .expect("mux preamble");
    let (mux, _in) = MuxConnection::start(MuxRole::Client, stdout, stdin);

    let spec = RemoteDesktopSessionSpec {
        workdir: RemotePath::from(ws.display().to_string()),
        thread_id: "th-remote-e2e".to_owned(),
        extra_env: vec![(
            "OPENAI_BASE_URL".to_owned(),
            "http://127.0.0.1:19999/v1".to_owned(),
        )],
        ..RemoteDesktopSessionSpec::default()
    };
    let stream = mux
        .open_stream(
            MuxChannelKind::Session,
            MuxOpenMetadata {
                workdir: Some(spec.workdir.clone()),
                desktop_session: Some(spec),
                ..MuxOpenMetadata::default()
            },
        )
        .await
        .expect("open desktop session stream");
    let (rd, mut wr) = tokio::io::split(stream.into_async_io());
    wr.write_all(b"{\"work_mode\":\"act\",\"action\":{\"type\":\"read_blackboard\"}}\n")
        .await
        .unwrap();
    wr.flush().await.unwrap();

    let mut lines = BufReader::new(rd).lines();
    let first = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .expect("first line timeout")
        .unwrap()
        .expect("first line");
    assert!(
        first.contains("http://127.0.0.1:") && first.contains("/v1") && !first.contains(":19999"),
        "expected OPENAI_BASE_URL rewritten to ephemeral LlmTunnel port, got: {first}"
    );
    let second = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .expect("second line timeout")
        .unwrap()
        .expect("second line");
    assert!(second.contains("local_done"), "expected local_done, got: {second}");

    let _ = send_control(&mux, RemoteControlRequest::ShutdownServer).await;
    mux.close();
    let _ = proxy.kill().await;
}

#[cfg(unix)]
#[tokio::test]
async fn control_rpc_blackboard_session_files_and_fact_cloud_roundtrip() {
    use qioqio_core::{BlackboardEntryKind, BlackboardLayer};
    use qioqio_daemon::{RemoteBlackboardOp, RemoteSessionFileKind};

    let home = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let tid = "th-rpc-e2e";
    let sess_dir = home.path().join("desktop-remote").join("sessions").join(tid);
    std::fs::create_dir_all(&sess_dir).unwrap();
    std::fs::write(
        sess_dir.join("events.jsonl"),
        "{\"id\":\"ev-1\",\"parent_id\":null,\"timestamp\":\"2026-12-29T14:00:00Z\",\"agent_id\":\"worker\",\"executor_kind\":{\"kind\":\"native\"},\"payload\":{\"type\":\"user_input\",\"content\":\"hello remote\",\"metadata\":{}}}\n",
    )
    .unwrap();

    let instance = format!("test-art-{}", std::process::id());
    let nonce = "nonce_artifacts_01";
    let mut proxy = Command::new(remote_server_bin())
        .args(["proxy", "--instance", &instance, "--nonce", nonce, "--idle-timeout-secs", "30"])
        .env("QIOQIO_HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn proxy for artifacts e2e");
    let stdin = proxy.stdin.take().unwrap();
    let mut stdout = proxy.stdout.take().unwrap();
    read_mux_preamble(&mut stdout, nonce, MUX_MAX_BANNER_BYTES)
        .await
        .expect("mux preamble");
    let (mux, _in) = MuxConnection::start(MuxRole::Client, stdout, stdin);
    let wd = RemotePath::from(ws.path().display().to_string());

    // 1. MutateBlackboard (Write) -> ReadBlackboard round-trip over Mux v2 + OutboundRedactor
    match send_control(
        &mux,
        RemoteControlRequest::MutateBlackboard {
            thread_id: tid.to_owned(),
            workdir: Some(wd.clone()),
            mutation: RemoteBlackboardOp::Write {
                key: "finding/rce".to_owned(),
                layer: BlackboardLayer::Core,
                kind: BlackboardEntryKind::Finding,
                value: serde_json::json!({"severity": "high"}),
                author: "user".to_owned(),
            },
        },
    )
    .await
    {
        RemoteControlResponse::BlackboardMutated { version, removed, .. } => {
            assert_eq!(version, Some(1));
            assert!(!removed);
        }
        other => panic!("unexpected MutateBlackboard response: {other:?}"),
    }

    match send_control(
        &mux,
        RemoteControlRequest::ReadBlackboard {
            thread_id: tid.to_owned(),
            workdir: Some(wd.clone()),
        },
    )
    .await
    {
        RemoteControlResponse::BlackboardData {
            backend, entries, ..
        } => {
            assert_eq!(backend, "jsonl_git");
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].key, "finding/rce");
        }
        other => panic!("unexpected ReadBlackboard response: {other:?}"),
    }

    // 2. DesktopSessionInfo + ReadSessionFile(EventsJsonl)
    match send_control(
        &mux,
        RemoteControlRequest::DesktopSessionInfo {
            thread_id: tid.to_owned(),
            workdir: Some(wd),
        },
    )
    .await
    {
        RemoteControlResponse::DesktopSessionInfo { info } => {
            assert!(info.has_events);
            assert!(info.blackboard_path.is_some());
            assert!(!info.has_facts_db);
        }
        other => panic!("unexpected DesktopSessionInfo response: {other:?}"),
    }

    match send_control(
        &mux,
        RemoteControlRequest::ReadSessionFile {
            thread_id: tid.to_owned(),
            file: RemoteSessionFileKind::EventsJsonl,
            tail_bytes: Some(65536),
        },
    )
    .await
    {
        RemoteControlResponse::SessionFile {
            content, truncated, ..
        } => {
            assert!(!truncated);
            assert!(content.contains("hello remote"));
        }
        other => panic!("unexpected ReadSessionFile response: {other:?}"),
    }

    // 3. FactCloudSnapshot reports uninitialized cleanly when remote has no facts.db
    match send_control(&mux, RemoteControlRequest::FactCloudSnapshot { limit: 50 }).await {
        RemoteControlResponse::FactCloudSnapshot {
            initialized,
            snapshot_json,
            ..
        } => {
            assert!(!initialized);
            assert!(snapshot_json.is_none());
        }
        other => panic!("unexpected FactCloudSnapshot response: {other:?}"),
    }

    let _ = send_control(&mux, RemoteControlRequest::ShutdownServer).await;
    mux.close();
    let _ = proxy.kill().await;
}
