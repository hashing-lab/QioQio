use std::sync::Arc;

use qioqio_core::SessionId;
use qioqio_daemon::{
    ClientFrame, DaemonHostConfig, DaemonSessionHost, MockSessionBackend, PROTOCOL_VERSION,
    ServerFrame, SshTarget, SshTunnelConfig, build_ssh_args, decode_server_frame, serve_stdio,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn serve_stdio_mixed_crlf_and_lf_frames() {
    let (backend, notify_rx) = MockSessionBackend::new(SessionId::from_string("sess-stdio-01"));
    let host = DaemonSessionHost::start(
        Arc::clone(&backend) as Arc<_>,
        notify_rx,
        DaemonHostConfig::default(),
    );

    let (client_to_server_tx, client_to_server_rx) = tokio::io::duplex(4096);
    let (server_to_client_tx, server_to_client_rx) = tokio::io::duplex(4096);

    let server_task = tokio::spawn(serve_stdio(host, client_to_server_rx, server_to_client_tx));

    let mut writer = client_to_server_tx;
    let mut reader = BufReader::new(server_to_client_rx);

    // Send Windows-style \r\n Hello frame
    let hello = format!(
        "{{\"type\":\"hello\",\"protocol_version\":{PROTOCOL_VERSION},\"client_os\":\"windows\",\"subscribe_from_seq\":0}}\r\n"
    );
    writer.write_all(hello.as_bytes()).await.unwrap();
    writer.flush().await.unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert!(line.ends_with('\n') && !line.ends_with("\r\n"));
    match decode_server_frame(&line).unwrap() {
        ServerFrame::Welcome { session_id, .. } => {
            assert_eq!(session_id.as_str(), "sess-stdio-01");
        }
        other => panic!("expected Welcome, got {other:?}"),
    }

    // Send Unix-style \n Ping, then Windows-style \r\n Ping, then mixed \r\n Detach
    writer
        .write_all(b"{\"type\":\"ping\",\"ts_ms\":10}\n{\"type\":\"ping\",\"ts_ms\":20}\r\n")
        .await
        .unwrap();
    writer.flush().await.unwrap();

    for expected_ts in [10u64, 20u64] {
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(
            decode_server_frame(&line).unwrap(),
            ServerFrame::Pong { ts_ms: expected_ts }
        );
    }

    writer
        .write_all(b"{\"type\":\"detach\"}\r\n")
        .await
        .unwrap();
    writer.flush().await.unwrap();

    server_task.await.unwrap().unwrap();
}

#[test]
fn ssh_uri_parsing_and_injection_guard() {
    let parsed = SshTarget::parse("ssh://alice@devbox.internal:2222/workspace/app").unwrap();
    assert_eq!(parsed.user.as_deref(), Some("alice"));
    assert_eq!(parsed.host, "devbox.internal");
    assert_eq!(parsed.port, Some(2222));
    assert_eq!(parsed.workdir, "/workspace/app");

    let home_rel = SshTarget::parse("ssh://buildhost/~/repo").unwrap();
    assert_eq!(home_rel.user, None);
    assert_eq!(home_rel.port, None);
    assert_eq!(home_rel.workdir, "~/repo");

    let args = build_ssh_args(&parsed, &SshTunnelConfig::default());
    assert_eq!(&args[0..3], &["-T", "-o", "BatchMode=yes"]);
    assert!(args.windows(2).any(|w| w == ["-p", "2222"]));
    assert!(args.iter().any(|a| a == "alice@devbox.internal"));
    assert!(
        args.last()
            .unwrap()
            .contains("daemon --stdio --workdir '/workspace/app'")
    );

    assert!(SshTarget::parse("http://host/path").is_err());
    assert!(SshTarget::parse("ssh://host/").is_err());
    assert!(SshTarget::parse("ssh://-oProxyCommand=evil/path").is_err());
    assert!(SshTarget::parse("ssh://-baduser@host/path").is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn ssh_tunnel_lifecycle_with_fake_ssh_script() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use qioqio_daemon::{AttachOptions, AttachTarget, attach_session, detach_session};
    use tempfile::TempDir;

    let dir = TempDir::new().unwrap();
    let args_log = dir.path().join("ssh_args.txt");
    let fake_ssh = dir.path().join("fake_ssh.py");

    let script = format!(
        r#"#!/usr/bin/env python3
import json, pathlib, sys

pathlib.Path({log_path:?}).write_text("\n".join(sys.argv[1:]), encoding="utf-8")

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    frame = json.loads(line)
    t = frame.get("type")
    if t == "hello":
        welcome = {{
            "type": "welcome",
            "session_id": "sess-ssh-01",
            "server_os": "windows",
            "current_head_seq": 0,
            "status_snapshot": {{
                "status": "active",
                "head_event_id": None,
                "current_seq": 0,
                "pending_hitl_count": 0,
                "attached_clients": 1,
                "active_agent": None,
                "summary": None,
            }},
        }}
        sys.stdout.write(json.dumps(welcome) + "\r\n")
        sys.stdout.flush()
    elif t == "ping":
        sys.stdout.write(json.dumps({{"type": "pong", "ts_ms": frame["ts_ms"]}}) + "\r\n")
        sys.stdout.flush()
    elif t == "detach":
        break
"#,
        log_path = args_log.to_string_lossy().as_ref()
    );

    fs::write(&fake_ssh, script).unwrap();
    fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o755)).unwrap();

    let mut session = attach_session(
        AttachTarget::Ssh {
            uri: "ssh://hunter@remote-win:2202/C:/work/repo".to_owned(),
            tunnel_config: SshTunnelConfig {
                ssh_binary: fake_ssh,
                remote_binary: "qioqio-harness".to_owned(),
                extra_ssh_args: Vec::new(),
            },
        },
        AttachOptions::default(),
    )
    .await
    .unwrap();

    assert_eq!(session.session_id().as_str(), "sess-ssh-01");
    assert_eq!(session.welcome.server_os, "windows");

    session.send(&ClientFrame::Ping { ts_ms: 999 }).await.unwrap();
    assert_eq!(
        session.recv().await.unwrap().unwrap(),
        ServerFrame::Pong { ts_ms: 999 }
    );

    let receipt = detach_session(&mut session).await.unwrap();
    assert_eq!(receipt.session_id.as_str(), "sess-ssh-01");

    let recorded_args = fs::read_to_string(&args_log).unwrap();
    assert!(recorded_args.contains("-T"));
    assert!(recorded_args.contains("BatchMode=yes"));
    assert!(recorded_args.contains("hunter@remote-win"));
    assert!(recorded_args.contains("daemon --stdio --workdir"));
}
