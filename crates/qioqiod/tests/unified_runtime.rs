use qioqio_core::SessionId;
use qioqio_daemon::{DaemonError, DaemonHostConfig, MockSessionBackend};
use qioqio_gateway_daemon::ServeOptions;
use qioqiod::{SubsystemMode, UnifiedDaemonOptions, UnifiedDaemonRuntime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn isolated_gateway_opts(home: &std::path::Path) -> ServeOptions {
    ServeOptions {
        ephemeral_ports: true,
        test_keychain: true,
        home_override: Some(home.to_path_buf()),
        ..ServeOptions::default()
    }
}

async fn http_get_health(port: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to control API");
    let req = format!(
        "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.expect("write GET");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    String::from_utf8_lossy(&buf).into_owned()
}

#[tokio::test]
async fn harness_only_mode_runs_multi_session_without_gateway() {
    let rt = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
        mode: SubsystemMode::HarnessOnly,
        gateway: ServeOptions::default(),
        session_registry_path: None,
        remote_hub_bind: None,
    })
    .await
    .expect("start harness-only");

    assert!(rt.gateway_ports().is_none());
    let mgr = rt.harness().expect("harness manager active");

    let sid = SessionId::from_string("sess-harness-only-1");
    let (backend, rx) = MockSessionBackend::new(sid.clone());
    mgr.register_session(backend, rx, DaemonHostConfig::default())
        .await
        .expect("register session");
    assert_eq!(mgr.list_sessions().await.len(), 1);

    let exit_code = rt.shutdown().await.expect("clean shutdown");
    assert_eq!(exit_code, 0);
}

#[tokio::test]
async fn gateway_only_mode_serves_health_without_harness() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let rt = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
        mode: SubsystemMode::GatewayOnly,
        gateway: isolated_gateway_opts(tmp.path()),
        session_registry_path: None,
        remote_hub_bind: None,
    })
    .await
    .expect("start gateway-only");

    assert!(rt.harness().is_none());
    let ports = rt.gateway_ports().expect("gateway ports bound");
    assert_ne!(ports.control, 0);

    let resp = http_get_health(ports.control).await;
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "unexpected resp: {resp}");
    assert!(resp.contains("\"status\":\"ok\""), "unexpected body: {resp}");

    let exit_code = rt.shutdown().await.expect("clean shutdown");
    assert_eq!(exit_code, 0);
}

#[tokio::test]
async fn unified_daemon_optional_remote_hub_serves_pwa_and_health() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let rt = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
        mode: SubsystemMode::HarnessOnly,
        gateway: ServeOptions::default(),
        session_registry_path: None,
        remote_hub_bind: Some("127.0.0.1:0".parse().unwrap()),
    })
    .await
    .expect("start harness with remote hub");

    let addr = rt.remote_hub_addr().expect("remote hub bound");
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    sock.write_all(
        format!("GET /api/remote/health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )
    .await
    .unwrap();
    let mut buf = Vec::new();
    sock.read_to_end(&mut buf).await.unwrap();
    let resp = String::from_utf8_lossy(&buf);
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "unexpected resp: {resp}");
    assert!(resp.contains("\"ok\":true"), "unexpected body: {resp}");

    let exit_code = rt.shutdown().await.expect("clean shutdown");
    assert_eq!(exit_code, 0);
}

#[tokio::test]
async fn unified_mode_cohosts_harness_unique_owner_and_gateway_control_api() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let rt = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
        mode: SubsystemMode::Unified,
        gateway: isolated_gateway_opts(tmp.path()),
        session_registry_path: None,
        remote_hub_bind: None,
    })
    .await
    .expect("start unified runtime");

    let mgr = rt.harness().expect("harness manager active");
    let ports = rt.gateway_ports().expect("gateway active");

    // Register session A and verify duplicate SessionId owner rejection.
    let sid_a = SessionId::from_string("sess-unified-a");
    let (b1, rx1) = MockSessionBackend::new(sid_a.clone());
    mgr.register_session(b1, rx1, DaemonHostConfig::default())
        .await
        .expect("register session A");

    let (b1_dup, rx1_dup) = MockSessionBackend::new(sid_a.clone());
    let dup_err = mgr
        .register_session(b1_dup, rx1_dup, DaemonHostConfig::default())
        .await
        .expect_err("duplicate SessionId owner must be rejected");
    assert!(
        matches!(dup_err, DaemonError::AddressInUse(_)),
        "expected AddressInUse, got {dup_err:?}"
    );

    // Register independent session B.
    let sid_b = SessionId::from_string("sess-unified-b");
    let (b2, rx2) = MockSessionBackend::new(sid_b.clone());
    mgr.register_session(b2, rx2, DaemonHostConfig::default())
        .await
        .expect("register session B");
    assert_eq!(mgr.list_sessions().await.len(), 2);

    // Concurrently verify Gateway Control API is serving in the same process.
    let resp = http_get_health(ports.control).await;
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "unexpected resp: {resp}");
    assert!(resp.contains("\"service\":\"qioqio-daemon\""), "unexpected body: {resp}");

    let exit_code = rt.shutdown().await.expect("clean unified shutdown");
    assert_eq!(exit_code, 0);
}

#[tokio::test]
async fn host_session_exposes_ipc_endpoint_and_tears_down_cleanly() {
    use qioqio_daemon::{
        AttachOptions, AttachTarget, HostedSessionsSnapshot, IpcEndpoint, attach_session,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let registry_path = tmp.path().join("run").join("qioqiod-sessions.json");
    let rt = UnifiedDaemonRuntime::start(UnifiedDaemonOptions {
        mode: SubsystemMode::HarnessOnly,
        gateway: ServeOptions::default(),
        session_registry_path: Some(registry_path.clone()),
        remote_hub_bind: None,
    })
    .await
    .expect("start harness-only");

    let initial_snap =
        HostedSessionsSnapshot::read_from_path(&registry_path).expect("read initial snapshot");
    assert!(initial_snap.sessions.is_empty());
    assert_eq!(initial_snap.mode, "harness_only");

    let sid = SessionId::from_string("sess-hosted-ipc-1");
    let (backend, rx) = MockSessionBackend::new(sid.clone());
    let ep = IpcEndpoint::UnixSocket(tmp.path().join("hosted-1.sock"));

    let handle = rt
        .host_session(backend, rx, DaemonHostConfig::default(), ep.clone())
        .await
        .expect("host session on ipc");
    assert_eq!(handle.session_id, sid);
    assert_eq!(rt.resolve_session_endpoint(&sid).await, Some(ep.clone()));

    let hosted = rt.list_hosted_sessions().await;
    assert_eq!(hosted.len(), 1);
    assert_eq!(hosted[0].summary.session_id, sid);
    assert_eq!(hosted[0].ipc_endpoint, Some(ep.clone()));

    let snap = HostedSessionsSnapshot::read_from_path(&registry_path).expect("read hosted snapshot");
    assert_eq!(snap.sessions.len(), 1);
    assert_eq!(snap.sessions[0].session_id, "sess-hosted-ipc-1");
    assert_eq!(
        snap.sessions[0].ipc_target.as_deref(),
        Some(ep.to_target_string().as_str())
    );

    let mut attached = attach_session(AttachTarget::Ipc(ep), AttachOptions::default())
        .await
        .expect("attach to hosted session");
    assert_eq!(attached.session_id(), &sid);
    attached.detach().await.expect("detach cleanly");

    assert!(rt.unhost_session(&sid).await.expect("unhost session"));
    assert!(rt.list_hosted_sessions().await.is_empty());
    let after_unhost =
        HostedSessionsSnapshot::read_from_path(&registry_path).expect("read after unhost");
    assert!(after_unhost.sessions.is_empty());

    assert_eq!(rt.shutdown().await.expect("clean shutdown"), 0);
}
