use std::sync::Arc;

use qioqio_core::{
    AgentId, EventEnvelope, EventLog, EventPayload, ExecutorKind, JsonlTreeEventLog, SessionId,
    SessionOwnerInfo, SessionWriteLock,
};
use qioqio_daemon::{
    BackendNotification, DaemonHostConfig, DaemonSessionBackend, IpcEndpoint, MockSessionBackend,
    async_trait,
};
use qioqio_gateway_daemon::ServeOptions;
use qioqiod::{
    HostedSessionManifest, HostedSessionManifestEntry, PersistedSessionLifecycleState,
    SessionRecoveryFactory, SubsystemMode, UnifiedDaemonExtensions, UnifiedDaemonOptions,
    UnifiedDaemonRuntime,
};
use tempfile::TempDir;
use tokio::sync::mpsc;

struct MockRecoveryFactory {
    dir: std::path::PathBuf,
}

#[async_trait]
impl SessionRecoveryFactory for MockRecoveryFactory {
    async fn recover_session(
        &self,
        entry: &HostedSessionManifestEntry,
    ) -> Result<
        (
            Arc<dyn DaemonSessionBackend>,
            mpsc::UnboundedReceiver<BackendNotification>,
            DaemonHostConfig,
            IpcEndpoint,
        ),
        qioqiod::UnifiedDaemonError,
    > {
        let sid = SessionId::from_string(&entry.session_id);
        let (backend, rx) =
            MockSessionBackend::with_jsonl_log(sid.clone(), entry.canonical_events_log.clone().into())?;
        let ep = IpcEndpoint::UnixSocket(self.dir.join(format!("{}.sock", entry.session_id)));
        Ok((backend, rx, DaemonHostConfig::default(), ep))
    }
}

#[tokio::test]
async fn manifest_persists_zero_secrets_and_recovery_respects_write_lock_conflict() {
    let tmp = TempDir::new().unwrap();
    let registry_path = tmp.path().join("run").join("qioqiod-sessions.json");
    let manifest_path = tmp.path().join("run").join("qioqiod-sessions.manifest.json");

    // Create two valid JsonlTreeEventLog sessions and one missing/broken session.
    let s1_dir = tmp.path().join("sessions").join("s-recover");
    let s1_log = s1_dir.join("events.jsonl");
    {
        let log = JsonlTreeEventLog::open_exclusive(
            &s1_log,
            SessionOwnerInfo::current("test", Some("s-recover")),
        )
        .unwrap();
        let ev = EventEnvelope::new(
            None,
            AgentId::from_string("main"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "initial task".to_owned(),
                metadata: Default::default(),
            },
        );
        log.append(ev).await.unwrap();
    }

    let s2_dir = tmp.path().join("sessions").join("s-locked");
    let s2_log = s2_dir.join("events.jsonl");
    let held_lock = {
        let lock = Arc::new(
            SessionWriteLock::try_acquire(
                &s2_log,
                SessionOwnerInfo::current("other-writer", Some("s-locked")),
            )
            .unwrap(),
        );
        let log = JsonlTreeEventLog::open_with_lock(&s2_log, Arc::clone(&lock)).unwrap();
        let ev = EventEnvelope::new(
            None,
            AgentId::from_string("main"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "held by other process".to_owned(),
                metadata: Default::default(),
            },
        );
        log.append(ev).await.unwrap();
        lock
    };

    let mut manifest = HostedSessionManifest::default();
    manifest.upsert(HostedSessionManifestEntry {
        session_id: "s-recover".to_owned(),
        workdir: tmp.path().display().to_string(),
        session_dir: s1_dir.display().to_string(),
        canonical_events_log: s1_log.display().to_string(),
        profile_name: "zero-day-audit".to_owned(),
        ipc_target_hint: None,
        lifecycle_state: PersistedSessionLifecycleState::Suspended,
        last_head_event_id: None,
        active_mission_id: Some("m-1".to_owned()),
        updated_at_ms: 1,
    });
    manifest.upsert(HostedSessionManifestEntry {
        session_id: "s-locked".to_owned(),
        workdir: tmp.path().display().to_string(),
        session_dir: s2_dir.display().to_string(),
        canonical_events_log: s2_log.display().to_string(),
        profile_name: "zero-day-audit".to_owned(),
        ipc_target_hint: None,
        lifecycle_state: PersistedSessionLifecycleState::Active,
        last_head_event_id: None,
        active_mission_id: None,
        updated_at_ms: 2,
    });
    manifest.upsert(HostedSessionManifestEntry {
        session_id: "s-missing".to_owned(),
        workdir: tmp.path().display().to_string(),
        session_dir: tmp.path().join("missing").display().to_string(),
        canonical_events_log: tmp.path().join("missing/events.jsonl").display().to_string(),
        profile_name: "minimal".to_owned(),
        ipc_target_hint: None,
        lifecycle_state: PersistedSessionLifecycleState::Active,
        last_head_event_id: None,
        active_mission_id: None,
        updated_at_ms: 3,
    });
    manifest.write_atomic(&manifest_path).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&manifest_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Verify zero plaintext secret fields exist in serialized manifest JSON.
    let raw_manifest = std::fs::read_to_string(&manifest_path).unwrap();
    for forbidden in ["auth_token", "api_key", "bearer_token", "client_secret", "env"] {
        assert!(
            !raw_manifest.contains(forbidden),
            "manifest must not store secret field {forbidden}: {raw_manifest}"
        );
    }

    let rt = UnifiedDaemonRuntime::start_with_extensions(
        UnifiedDaemonOptions {
            mode: SubsystemMode::HarnessOnly,
            gateway: ServeOptions::default(),
            session_registry_path: Some(registry_path.clone()),
            remote_hub_bind: None,
        },
        UnifiedDaemonExtensions {
            session_manifest_path: Some(manifest_path.clone()),
            missions_db_path: Some(tmp.path().join("missions.db")),
            recovery_factory: Some(Arc::new(MockRecoveryFactory {
                dir: tmp.path().join("run"),
            })),
            ..UnifiedDaemonExtensions::default()
        },
    )
    .await
    .unwrap();

    let report = rt.recover_persisted_sessions().await.unwrap();
    assert_eq!(report.recovered, vec![SessionId::from_string("s-recover")]);
    assert_eq!(
        report.conflict_skipped,
        vec![SessionId::from_string("s-locked")]
    );
    assert_eq!(
        report.invalid_skipped,
        vec![SessionId::from_string("s-missing")]
    );

    // Re-read manifest and verify fail-closed conflict_skipped persisted.
    let reloaded = HostedSessionManifest::read_from_path(&manifest_path).unwrap();
    let locked_entry = reloaded
        .sessions
        .iter()
        .find(|e| e.session_id == "s-locked")
        .unwrap();
    assert_eq!(
        locked_entry.lifecycle_state,
        PersistedSessionLifecycleState::ConflictSkipped
    );

    drop(held_lock);
    assert_eq!(rt.shutdown().await.unwrap(), 0);
}
