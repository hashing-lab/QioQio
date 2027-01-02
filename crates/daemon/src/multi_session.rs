//! Multi-session host registry enforcing a single active owner per [`SessionId`].
//!
//! Used by `qioqiod` (and embedders) to host multiple isolated Harness sessions
//! inside one process while preventing dual-owner corruption on the same session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_core::{SessionId, SessionStatus};
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, mpsc};

use crate::backend::{BackendNotification, DaemonSessionBackend};
use crate::error::{DaemonError, DaemonResult};
use crate::protocol::MissionSummarySnapshot;
use crate::server::{DaemonHostConfig, DaemonSessionHost};

/// Schema version for [`HostedSessionsSnapshot`].
pub const HOSTED_SESSIONS_SCHEMA_VERSION: u32 = 1;

/// Point-in-time summary of a hosted session inside [`MultiSessionManager`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedSessionSummary {
    pub session_id: SessionId,
    pub status: SessionStatus,
    pub head_seq: u64,
    pub attached_clients: usize,
    pub pending_hitl_count: usize,
}

/// Serializable discovery record for a hosted Harness session exposed by `qioqiod`.
///
/// Intentionally carries zero authentication secrets or tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedSessionRecord {
    pub session_id: String,
    pub status: SessionStatus,
    pub head_seq: u64,
    pub attached_clients: usize,
    pub pending_hitl_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipc_target: Option<String>,
}

/// Atomic discovery snapshot written by `qioqiod` so GPUI Desktop and CLI clients can list
/// and attach to live hosted Harness sessions without hardcoding socket paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedSessionsSnapshot {
    pub schema_version: u32,
    pub pid: u32,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_control_port: Option<u16>,
    #[serde(default)]
    pub sessions: Vec<HostedSessionRecord>,
}

impl Default for HostedSessionsSnapshot {
    fn default() -> Self {
        Self {
            schema_version: HOSTED_SESSIONS_SCHEMA_VERSION,
            pid: std::process::id(),
            mode: "unified".to_owned(),
            gateway_control_port: None,
            sessions: Vec::new(),
        }
    }
}

impl HostedSessionsSnapshot {
    /// Atomically persists the discovery snapshot to `path` (temp file + rename, `0600` on Unix).
    pub fn write_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let encoded = serde_json::to_vec_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_name = format!(
            ".{}.tmp.{}.{seq}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("sessions"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        std::fs::write(&tmp_path, encoded)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }

    /// Reads a discovery snapshot from `path`.
    pub fn read_from_path(path: &Path) -> std::io::Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        serde_json::from_str(&raw)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    }
}

/// Resolves the default local path for the `qioqiod` hosted-session discovery snapshot.
///
/// Priority: `$QIOQIO_HOME/run/qioqiod-sessions.json` -> `$HOME/.qioqio/run/qioqiod-sessions.json`
/// -> `<temp_dir>/qioqio/run/qioqiod-sessions.json`.
#[must_use]
pub fn default_session_registry_path(qioqio_home: Option<&str>, home: Option<&str>) -> PathBuf {
    let base = if let Some(dir) = qioqio_home.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(dir)
    } else if let Some(dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(dir).join(".qioqio")
    } else {
        std::env::temp_dir().join("qioqio")
    };
    base.join("run").join("qioqiod-sessions.json")
}

/// Thread-safe multi-session registry guaranteeing unique active ownership per [`SessionId`].
#[derive(Default)]
pub struct MultiSessionManager {
    sessions: RwLock<HashMap<SessionId, Arc<DaemonSessionHost>>>,
}

impl MultiSessionManager {
    /// Creates an empty multi-session manager.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
        }
    }

    /// Registers and starts a new [`DaemonSessionHost`] for `backend.session_id()`.
    ///
    /// Fails closed with [`DaemonError::AddressInUse`] if an active host already owns
    /// the same [`SessionId`].
    pub async fn register_session(
        &self,
        backend: Arc<dyn DaemonSessionBackend>,
        notifications: mpsc::UnboundedReceiver<BackendNotification>,
        config: DaemonHostConfig,
    ) -> DaemonResult<Arc<DaemonSessionHost>> {
        let session_id = backend.session_id();
        let mut guard = self.sessions.write().await;
        if guard.contains_key(&session_id) {
            return Err(DaemonError::AddressInUse(format!(
                "session '{session_id}' already has an active owner"
            )));
        }
        let host = DaemonSessionHost::start(backend, notifications, config);
        guard.insert(session_id, Arc::clone(&host));
        Ok(host)
    }

    /// Looks up an active session host by [`SessionId`].
    pub async fn get(&self, session_id: &SessionId) -> Option<Arc<DaemonSessionHost>> {
        self.sessions.read().await.get(session_id).cloned()
    }

    /// Returns the number of currently registered active sessions.
    pub async fn len(&self) -> usize {
        self.sessions.read().await.len()
    }

    /// Returns `true` when no sessions are currently registered.
    pub async fn is_empty(&self) -> bool {
        self.sessions.read().await.is_empty()
    }

    /// Lists summaries for all currently hosted sessions (sorted by `SessionId`).
    pub async fn list_sessions(&self) -> Vec<ManagedSessionSummary> {
        let hosts: Vec<Arc<DaemonSessionHost>> = {
            let guard = self.sessions.read().await;
            guard.values().cloned().collect()
        };
        let mut summaries = Vec::with_capacity(hosts.len());
        for host in hosts {
            let snap = host.status_snapshot().await;
            summaries.push(ManagedSessionSummary {
                session_id: host.session_id(),
                status: snap.status,
                head_seq: snap.current_seq,
                attached_clients: snap.attached_clients,
                pending_hitl_count: snap.pending_hitl_count,
            });
        }
        summaries.sort_by(|a, b| a.session_id.as_str().cmp(b.session_id.as_str()));
        summaries
    }

    /// Unregisters `session_id` and triggers graceful host + backend shutdown so ownership is released.
    pub async fn remove_session(&self, session_id: &SessionId) -> Option<Arc<DaemonSessionHost>> {
        let removed = self.sessions.write().await.remove(session_id);
        if let Some(host) = &removed {
            host.shutdown().await;
        }
        removed
    }

    /// Triggers graceful host + backend shutdown on every hosted session and clears the registry.
    pub async fn shutdown_all(&self) {
        let drained: Vec<Arc<DaemonSessionHost>> = {
            let mut guard = self.sessions.write().await;
            guard.drain().map(|(_, host)| host).collect()
        };
        for host in drained {
            host.shutdown().await;
        }
    }

    /// Pauses a hosted session by [`SessionId`].
    pub async fn pause_session(
        &self,
        session_id: &SessionId,
        release_lock: bool,
    ) -> DaemonResult<()> {
        let host = self.get(session_id).await.ok_or_else(|| {
            DaemonError::InvalidTarget(format!("session '{}' is not hosted", session_id))
        })?;
        host.pause(release_lock).await
    }

    /// Resumes a paused hosted session by [`SessionId`].
    pub async fn resume_session(&self, session_id: &SessionId) -> DaemonResult<()> {
        let host = self.get(session_id).await.ok_or_else(|| {
            DaemonError::InvalidTarget(format!("session '{}' is not hosted", session_id))
        })?;
        host.resume().await
    }

    /// Broadcasts an authoritative [`MissionSummarySnapshot`] to all currently hosted sessions.
    pub async fn publish_mission_summary_all(&self, snapshot: &MissionSummarySnapshot) {
        let hosts: Vec<Arc<DaemonSessionHost>> = {
            let guard = self.sessions.read().await;
            guard.values().cloned().collect()
        };
        for host in hosts {
            host.publish_mission_summary(snapshot.clone());
        }
    }

    /// Broadcasts an actionable alert to all currently hosted sessions.
    pub async fn broadcast_alert_all(&self, kind: &str, message: String, options: Vec<String>) {
        let hosts: Vec<Arc<DaemonSessionHost>> = {
            let guard = self.sessions.read().await;
            guard.values().cloned().collect()
        };
        for host in hosts {
            host.publish_actionable_alert(kind.to_owned(), message.clone(), options.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MockSessionBackend;

    #[tokio::test]
    async fn enforces_unique_session_owner_and_clean_release() {
        let mgr = MultiSessionManager::new();
        assert!(mgr.is_empty().await);

        let sid1 = SessionId::from_string("s-alpha");
        let sid2 = SessionId::from_string("s-beta");

        let (b1, rx1) = MockSessionBackend::new(sid1.clone());
        mgr.register_session(b1, rx1, DaemonHostConfig::default())
            .await
            .expect("register s-alpha");

        // Duplicate owner must be rejected.
        let (b1_dup, rx1_dup) = MockSessionBackend::new(sid1.clone());
        let err = mgr
            .register_session(b1_dup, rx1_dup, DaemonHostConfig::default())
            .await
            .expect_err("duplicate owner rejected");
        assert!(matches!(err, DaemonError::AddressInUse(_)));

        // Distinct session registers cleanly.
        let (b2, rx2) = MockSessionBackend::new(sid2.clone());
        mgr.register_session(b2, rx2, DaemonHostConfig::default())
            .await
            .expect("register s-beta");

        let list = mgr.list_sessions().await;
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].session_id, sid1);
        assert_eq!(list[1].session_id, sid2);

        // Removing releases ownership so re-registering succeeds.
        assert!(mgr.remove_session(&sid1).await.is_some());
        assert_eq!(mgr.len().await, 1);

        let (b1_re, rx1_re) = MockSessionBackend::new(sid1.clone());
        mgr.register_session(b1_re, rx1_re, DaemonHostConfig::default())
            .await
            .expect("re-register after release");

        mgr.shutdown_all().await;
        assert!(mgr.is_empty().await);
    }
}
