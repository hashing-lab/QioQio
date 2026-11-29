use std::sync::Arc;

use qioqio_core::{EventPayload, SessionId};
use qioqio_daemon::{
    AttachOptions, AttachTarget, DaemonHostConfig, DaemonRunOptions, MockSessionBackend,
    ServerFrame, attach_session, detach_session, start_daemon,
};
use tempfile::TempDir;

#[cfg(unix)]
fn test_ipc_endpoint(dir: &TempDir, name: &str) -> qioqio_daemon::IpcEndpoint {
    qioqio_daemon::IpcEndpoint::UnixSocket(dir.path().join(format!("{name}.sock")))
}

#[cfg(windows)]
fn test_ipc_endpoint(_dir: &TempDir, name: &str) -> qioqio_daemon::IpcEndpoint {
    qioqio_daemon::IpcEndpoint::NamedPipe(format!(r"\\.\pipe\qioqio-test-{name}-{}", std::process::id()))
}

#[tokio::test]
async fn daemon_cold_replay_recovers_evicted_ring_and_persisted_restart_zero_gaps() {
    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("events.jsonl");
    let ep1 = test_ipc_endpoint(&dir, "cold_ring");
    let session_id = SessionId::from_string("sess-cold-01");

    // Part A: small 16-event memory buffer overflows when 50 events are emitted.
    let (backend1, notify1) =
        MockSessionBackend::with_jsonl_log(session_id.clone(), log_path.clone()).unwrap();
    let mut opts1 = DaemonRunOptions::for_ipc(ep1.clone());
    opts1.host_config = DaemonHostConfig {
        max_memory_events: 16,
        broadcast_capacity: 64,
        ..DaemonHostConfig::default()
    };
    let running1 = start_daemon(Arc::clone(&backend1) as Arc<_>, notify1, opts1)
        .await
        .unwrap();

    for i in 1..=50 {
        backend1
            .emit_text_event("worker", format!("evt-{i}"))
            .await
            .unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    assert_eq!(running1.host.current_head_seq().await, 50);

    let mut client1 = attach_session(
        AttachTarget::Ipc(ep1),
        AttachOptions {
            subscribe_from_seq: 3,
            client_os: "linux".to_owned(),
            ..AttachOptions::default()
        },
    )
    .await
    .unwrap();

    let mut replayed = Vec::new();
    for _ in 4..=50 {
        let ServerFrame::EventDelta { seq, event } = client1.recv().await.unwrap().unwrap() else {
            panic!("expected EventDelta during cold+hot catch-up");
        };
        let EventPayload::UserInput { content, .. } = event.payload else {
            panic!("expected UserInput");
        };
        replayed.push((seq, content));
    }
    let expected: Vec<(u64, String)> = (4..=50).map(|i| (i, format!("evt-{i}"))).collect();
    assert_eq!(replayed, expected);

    // Live event #51 continues seamlessly without gap or duplicate.
    backend1.emit_text_event("worker", "evt-51").await.unwrap();
    let ServerFrame::EventDelta { seq, event } = client1.recv().await.unwrap().unwrap() else {
        panic!("expected live EventDelta 51");
    };
    assert_eq!(seq, 51);
    let EventPayload::UserInput { content, .. } = event.payload else {
        panic!("expected UserInput");
    };
    assert_eq!(content, "evt-51");

    detach_session(&mut client1).await.unwrap();
    running1.shutdown();
    running1.wait().await.unwrap();

    // Part B: daemon restarts over persisted events.jsonl with empty memory buffer.
    let ep2 = test_ipc_endpoint(&dir, "cold_restart");
    let (backend2, notify2) =
        MockSessionBackend::with_jsonl_log(session_id, log_path).unwrap();
    let mut opts2 = DaemonRunOptions::for_ipc(ep2.clone());
    opts2.host_config = DaemonHostConfig {
        max_memory_events: 16,
        broadcast_capacity: 64,
        ..DaemonHostConfig::default()
    };
    let running2 = start_daemon(Arc::clone(&backend2) as Arc<_>, notify2, opts2)
        .await
        .unwrap();
    assert_eq!(running2.host.current_head_seq().await, 51);

    let mut client2 = attach_session(
        AttachTarget::Ipc(ep2),
        AttachOptions {
            subscribe_from_seq: 10,
            client_os: "linux".to_owned(),
            ..AttachOptions::default()
        },
    )
    .await
    .unwrap();
    let mut restarted_replay = Vec::new();
    for _ in 11..=51 {
        let ServerFrame::EventDelta { seq, event } = client2.recv().await.unwrap().unwrap() else {
            panic!("expected EventDelta on restart catch-up");
        };
        let EventPayload::UserInput { content, .. } = event.payload else {
            panic!("expected UserInput");
        };
        restarted_replay.push((seq, content));
    }
    let expected2: Vec<(u64, String)> = (11..=51).map(|i| (i, format!("evt-{i}"))).collect();
    assert_eq!(restarted_replay, expected2);

    backend2.emit_text_event("worker", "evt-52").await.unwrap();
    let ServerFrame::EventDelta { seq, .. } = client2.recv().await.unwrap().unwrap() else {
        panic!("expected live EventDelta 52");
    };
    assert_eq!(seq, 52);

    detach_session(&mut client2).await.unwrap();
    running2.shutdown();
    running2.wait().await.unwrap();
}
