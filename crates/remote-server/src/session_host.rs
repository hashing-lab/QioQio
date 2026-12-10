//! Remote session registry bridging in-process [`MultiSessionManager`] hosts and spawned
//! `qioqio-harness daemon` worker processes without pulling TUI dependencies into the remote server.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use qioqio_core::{SessionId, SessionStatus};
use qioqio_daemon::{
    BackendNotification, DaemonError, DaemonHostConfig, DaemonResult, DaemonSessionBackend,
    IpcEndpoint, MultiSessionManager, MuxStream, RemotePath, RemoteSessionSummary,
    connect_raw_ipc, serve_connection,
};
use tokio::process::{Child, Command};
use tokio::sync::{RwLock, mpsc};
use uuid::Uuid;

use crate::workspace::expand_remote_path;

enum HostedEntry {
    InProcess {
        session_id: SessionId,
        workdir: RemotePath,
    },
    ExternalWorker(Box<ExternalWorkerEntry>),
}

struct ExternalWorkerEntry {
    session_id: String,
    workdir: RemotePath,
    ipc_endpoint: IpcEndpoint,
    _child: Child,
}

/// Manages active Harness sessions owned by a persistent `qioqio-remote-server` instance.
pub struct RemoteSessionRegistry {
    in_process: Arc<MultiSessionManager>,
    entries: RwLock<HashMap<String, HostedEntry>>,
    run_dir: PathBuf,
}

impl RemoteSessionRegistry {
    #[must_use]
    pub fn new(run_dir: PathBuf) -> Self {
        Self {
            in_process: Arc::new(MultiSessionManager::new()),
            entries: RwLock::new(HashMap::new()),
            run_dir,
        }
    }

    /// Exposes the underlying [`MultiSessionManager`] so optional Mobile/Browser Remote Hub
    /// endpoints share the exact same single-owner session registry.
    #[must_use]
    pub fn multi_session_manager(&self) -> Arc<MultiSessionManager> {
        Arc::clone(&self.in_process)
    }

    /// Registers an in-process [`DaemonSessionBackend`] (used by tests and embedded runtimes).
    pub async fn register_in_process(
        &self,
        workdir: RemotePath,
        backend: Arc<dyn DaemonSessionBackend>,
        notifications: mpsc::UnboundedReceiver<BackendNotification>,
        config: DaemonHostConfig,
    ) -> DaemonResult<RemoteSessionSummary> {
        let session_id = backend.session_id();
        let host = self
            .in_process
            .register_session(backend, notifications, config)
            .await?;
        let snap = host.status_snapshot().await;
        let id_str = session_id.as_str().to_owned();
        self.entries.write().await.insert(
            id_str.clone(),
            HostedEntry::InProcess {
                session_id,
                workdir: workdir.clone(),
            },
        );
        Ok(RemoteSessionSummary {
            session_id: id_str,
            workdir,
            status: snap.status,
            head_seq: snap.current_seq,
            attached_clients: snap.attached_clients,
            pending_hitl_count: snap.pending_hitl_count,
        })
    }

    /// Returns the number of currently tracked sessions.
    pub async fn active_count(&self) -> usize {
        self.entries.read().await.len()
    }

    /// Lists all active sessions hosted by this remote server.
    pub async fn list_sessions(&self) -> Vec<RemoteSessionSummary> {
        let mut out = Vec::new();
        let guard = self.entries.read().await;
        for entry in guard.values() {
            match entry {
                HostedEntry::InProcess {
                    session_id,
                    workdir,
                } => {
                    if let Some(host) = self.in_process.get(session_id).await {
                        let snap = host.status_snapshot().await;
                        out.push(RemoteSessionSummary {
                            session_id: session_id.as_str().to_owned(),
                            workdir: workdir.clone(),
                            status: snap.status,
                            head_seq: snap.current_seq,
                            attached_clients: snap.attached_clients,
                            pending_hitl_count: snap.pending_hitl_count,
                        });
                    }
                }
                HostedEntry::ExternalWorker(worker) => {
                    out.push(RemoteSessionSummary {
                        session_id: worker.session_id.clone(),
                        workdir: worker.workdir.clone(),
                        status: SessionStatus::Active,
                        head_seq: 0,
                        attached_clients: 0,
                        pending_hitl_count: 0,
                    });
                }
            }
        }
        out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        out
    }

    /// Opens an existing session or spawns a `qioqio-harness daemon` worker for `workdir`.
    pub async fn open_or_spawn_session(
        &self,
        workdir: RemotePath,
        profile: Option<String>,
        requested_id: Option<String>,
    ) -> DaemonResult<RemoteSessionSummary> {
        if let Some(ref sid) = requested_id
            && self.entries.read().await.contains_key(sid)
            && let Some(found) = self
                .list_sessions()
                .await
                .into_iter()
                .find(|s| s.session_id == *sid)
        {
            return Ok(found);
        }

        let resolved_dir = expand_remote_path(&workdir);
        if !resolved_dir.is_dir() {
            return Err(DaemonError::InvalidTarget(format!(
                "remote session workdir '{}' does not exist",
                resolved_dir.display()
            )));
        }
        let harness_bin = find_harness_binary().ok_or_else(|| {
            DaemonError::Backend(
                "qioqio-harness binary not found on remote host (set QIOQIO_HARNESS_BIN or place it alongside qioqio-remote-server)".to_owned(),
            )
        })?;

        let sid = requested_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("rem-{}", &Uuid::new_v4().simple().to_string()[..12]));
        std::fs::create_dir_all(&self.run_dir)?;

        #[cfg(unix)]
        let ipc_endpoint = IpcEndpoint::UnixSocket(self.run_dir.join(format!("sess-{sid}.sock")));
        #[cfg(windows)]
        let ipc_endpoint = IpcEndpoint::default_for_session(&format!("rem-{sid}"))?;

        let mut cmd = Command::new(&harness_bin);
        cmd.arg("daemon")
            .arg("--workdir")
            .arg(&resolved_dir)
            .arg("--session-id")
            .arg(&sid)
            .arg("--ipc-path")
            .arg(ipc_endpoint.to_target_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(prof) = profile.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--profile").arg(prof);
        }
        let child = cmd.spawn()?;

        // Poll until worker binds its local IPC endpoint.
        let mut ready = false;
        for _ in 0..80 {
            if connect_raw_ipc(&ipc_endpoint).await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !ready {
            return Err(DaemonError::Timeout(format!(
                "timed out waiting for qioqio-harness worker '{sid}' to bind IPC"
            )));
        }

        let canonical_wd = RemotePath::from(resolved_dir.display().to_string());
        self.entries.write().await.insert(
            sid.clone(),
            HostedEntry::ExternalWorker(Box::new(ExternalWorkerEntry {
                session_id: sid.clone(),
                workdir: canonical_wd.clone(),
                ipc_endpoint,
                _child: child,
            })),
        );
        Ok(RemoteSessionSummary {
            session_id: sid,
            workdir: canonical_wd,
            status: SessionStatus::Active,
            head_seq: 0,
            attached_clients: 0,
            pending_hitl_count: 0,
        })
    }

    /// Attaches a `MuxChannelKind::Session` stream to an in-process or worker-hosted session.
    pub async fn attach_stream(&self, stream: MuxStream) -> DaemonResult<()> {
        let meta = stream.metadata().clone();
        let target_id = if let Some(sid) = meta.session_id {
            sid
        } else if let Some(wd) = meta.workdir {
            self.open_or_spawn_session(wd, meta.profile, None)
                .await?
                .session_id
        } else {
            return Err(DaemonError::InvalidTarget(
                "Session mux stream requires either session_id or workdir".to_owned(),
            ));
        };

        let target = {
            let guard = self.entries.read().await;
            match guard.get(&target_id) {
                Some(HostedEntry::InProcess { session_id, .. }) => {
                    AttachRoute::InProcess(session_id.clone())
                }
                Some(HostedEntry::ExternalWorker(worker)) => {
                    AttachRoute::External(worker.ipc_endpoint.clone())
                }
                None => {
                    return Err(DaemonError::InvalidTarget(format!(
                        "remote session '{target_id}' not found"
                    )));
                }
            }
        };

        let mut io = stream.into_async_io();
        match target {
            AttachRoute::InProcess(sid) => {
                let Some(host) = self.in_process.get(&sid).await else {
                    return Err(DaemonError::InvalidTarget(format!(
                        "in-process session '{sid}' unavailable"
                    )));
                };
                let (rd, wr) = tokio::io::split(io);
                serve_connection(host, rd, wr).await
            }
            AttachRoute::External(ep) => {
                let mut worker_ipc = connect_raw_ipc(&ep).await?;
                let _ = tokio::io::copy_bidirectional(&mut io, &mut worker_ipc).await;
                Ok(())
            }
        }
    }
}

enum AttachRoute {
    InProcess(SessionId),
    External(IpcEndpoint),
}

fn find_harness_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("QIOQIO_HARNESS_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let bin_name = if cfg!(windows) {
        "qioqio-harness.exe"
    } else {
        "qioqio-harness"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}
