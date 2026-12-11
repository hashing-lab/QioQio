//! QioQio v0.8 unified daemon composition root (`qioqiod`).
//!
//! Co-hosts the Harness multi-session host ([`qioqio_daemon::MultiSessionManager`]) and
//! the Gateway control/data-plane runtime ([`qioqio_gateway_daemon`]) inside a single
//! product service while keeping both subsystems independently activatable:
//!
//! - [`SubsystemMode::HarnessOnly`]: runs the Harness multi-session host without starting
//!   Gateway listeners or touching OS network configuration.
//! - [`SubsystemMode::GatewayOnly`]: runs the Gateway Control API / proxy runtime without
//!   initializing any Harness agent loop.
//! - [`SubsystemMode::Unified`]: co-hosts both subsystems in one process with coordinated
//!   graceful shutdown.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_core::SessionId;
use qioqio_daemon::{
    BackendNotification, DaemonError as HarnessDaemonError, DaemonHostConfig, DaemonSessionBackend,
    DaemonSessionHost, HOSTED_SESSIONS_SCHEMA_VERSION, HostedSessionRecord, HostedSessionsSnapshot,
    IpcEndpoint, IpcListener, ManagedSessionSummary, MultiSessionManager, RemoteHubConfig,
    RemoteHubServer, RemoteHubState,
};
use qioqio_gateway_daemon::{
    DaemonError as GatewayDaemonError, DaemonRuntime, ResolvedPorts, ServeOptions,
    start_runtime as start_gateway_runtime,
};
pub use qioqio_gateway_daemon::schedules::tick_due_schedules_once;
use thiserror::Error;
use tokio::sync::{RwLock, mpsc};
use tokio::task::JoinHandle;

/// Which subsystems [`UnifiedDaemonRuntime`] activates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubsystemMode {
    /// Co-host both Harness multi-session manager and Gateway runtime.
    #[default]
    Unified,
    /// Harness multi-session manager only (no Gateway listeners or network takeover).
    HarnessOnly,
    /// Gateway Control API and proxy runtime only (no Harness agent runtime).
    GatewayOnly,
}

impl SubsystemMode {
    #[must_use]
    pub const fn runs_harness(self) -> bool {
        matches!(self, Self::Unified | Self::HarnessOnly)
    }

    #[must_use]
    pub const fn runs_gateway(self) -> bool {
        matches!(self, Self::Unified | Self::GatewayOnly)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unified => "unified",
            Self::HarnessOnly => "harness_only",
            Self::GatewayOnly => "gateway_only",
        }
    }
}

/// Startup options for [`UnifiedDaemonRuntime`].
#[derive(Clone, Default)]
pub struct UnifiedDaemonOptions {
    pub mode: SubsystemMode,
    pub gateway: ServeOptions,
    /// Optional path to atomically publish [`HostedSessionsSnapshot`] for local clients
    /// (GPUI Desktop / CLI `attach`). When `None`, no discovery file is written.
    pub session_registry_path: Option<PathBuf>,
    /// Optional loopback HTTP+WebSocket Remote Hub bind; remote clients must use an encrypted proxy or tunnel.
    /// Defaults to `None` (remote access OFF by default).
    pub remote_hub_bind: Option<SocketAddr>,
}

/// Errors returned by [`UnifiedDaemonRuntime`] lifecycle operations.
#[derive(Debug, Error)]
pub enum UnifiedDaemonError {
    #[error("harness subsystem is disabled in mode {0:?}")]
    HarnessDisabled(SubsystemMode),

    #[error("harness subsystem error: {0}")]
    Harness(#[from] HarnessDaemonError),

    #[error("gateway subsystem error: {0}")]
    Gateway(#[from] GatewayDaemonError),

    #[error("gateway supervisor task panicked: {0}")]
    GatewayTaskJoin(String),
}

/// Handle returned when a Harness session is registered and bound to a local IPC endpoint.
#[derive(Clone, Debug)]
pub struct HostedSessionHandle {
    pub session_id: SessionId,
    pub ipc_endpoint: IpcEndpoint,
    pub host: Arc<DaemonSessionHost>,
}

/// Summary of a hosted session paired with its bound local IPC endpoint (when exposed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedSessionInfo {
    pub summary: ManagedSessionSummary,
    pub ipc_endpoint: Option<IpcEndpoint>,
}

struct RunningGateway {
    runtime: Arc<DaemonRuntime>,
    ports: ResolvedPorts,
    join: JoinHandle<qioqio_gateway_daemon::Result<i32>>,
}

struct HostedListener {
    endpoint: IpcEndpoint,
    task: JoinHandle<qioqio_daemon::DaemonResult<()>>,
}

struct RunningRemoteHub {
    addr: SocketAddr,
    state: Arc<RemoteHubState>,
    join: JoinHandle<qioqio_daemon::DaemonResult<()>>,
}

/// Running handle for the unified `qioqiod` service.
pub struct UnifiedDaemonRuntime {
    mode: SubsystemMode,
    harness: Option<Arc<MultiSessionManager>>,
    hosted_listeners: RwLock<HashMap<SessionId, HostedListener>>,
    gateway: Option<RunningGateway>,
    remote_hub: Option<RunningRemoteHub>,
    session_registry_path: Option<PathBuf>,
}

impl UnifiedDaemonRuntime {
    /// Starts the requested QioQio subsystems and returns once bound.
    pub async fn start(options: UnifiedDaemonOptions) -> Result<Self, UnifiedDaemonError> {
        let harness = options
            .mode
            .runs_harness()
            .then(|| Arc::new(MultiSessionManager::new()));

        let gateway = if options.mode.runs_gateway() {
            qioqio_gateway::tls::ensure_crypto_provider();
            let started = start_gateway_runtime(options.gateway).await?;
            let runtime = Arc::clone(&started.runtime);
            let ports = started.ports;
            let join = tokio::spawn(async move { started.run_until_shutdown().await });
            Some(RunningGateway {
                runtime,
                ports,
                join,
            })
        } else {
            None
        };

        let remote_hub = if let Some(bind_addr) = options.remote_hub_bind {
            let mgr = harness
                .as_ref()
                .map(Arc::clone)
                .unwrap_or_else(|| Arc::new(MultiSessionManager::new()));
            let mut hub_cfg = RemoteHubConfig::loopback(bind_addr.port());
            hub_cfg.bind_addr = bind_addr;
            hub_cfg.session_registry_path = options.session_registry_path.clone();
            let hub_state = RemoteHubState::new(mgr, hub_cfg, None);
            let server = RemoteHubServer::bind(Arc::clone(&hub_state)).await?;
            let addr = server.local_addr();
            let join = tokio::spawn(async move { server.serve().await });
            Some(RunningRemoteHub {
                addr,
                state: hub_state,
                join,
            })
        } else {
            None
        };

        let rt = Self {
            mode: options.mode,
            harness,
            hosted_listeners: RwLock::new(HashMap::new()),
            gateway,
            remote_hub,
            session_registry_path: options.session_registry_path,
        };
        rt.sync_session_registry().await;
        Ok(rt)
    }

    #[must_use]
    pub const fn mode(&self) -> SubsystemMode {
        self.mode
    }

    #[must_use]
    pub fn harness(&self) -> Option<&Arc<MultiSessionManager>> {
        self.harness.as_ref()
    }

    /// Registers a Harness session under unique ownership and exposes it on `ipc_endpoint`.
    ///
    /// Rolls back registration cleanly if binding `ipc_endpoint` fails.
    pub async fn host_session(
        &self,
        backend: Arc<dyn DaemonSessionBackend>,
        notifications: mpsc::UnboundedReceiver<BackendNotification>,
        host_config: DaemonHostConfig,
        ipc_endpoint: IpcEndpoint,
    ) -> Result<HostedSessionHandle, UnifiedDaemonError> {
        let Some(mgr) = self.harness.as_ref() else {
            return Err(UnifiedDaemonError::HarnessDisabled(self.mode));
        };
        let session_id = backend.session_id();
        let host = mgr
            .register_session(backend, notifications, host_config)
            .await?;

        let listener = match IpcListener::bind(&ipc_endpoint).await {
            Ok(listener) => listener,
            Err(err) => {
                let _ = mgr.remove_session(&session_id).await;
                return Err(UnifiedDaemonError::Harness(err));
            }
        };

        let serve_host = Arc::clone(&host);
        let task = tokio::spawn(async move { listener.serve(serve_host).await });
        self.hosted_listeners.write().await.insert(
            session_id.clone(),
            HostedListener {
                endpoint: ipc_endpoint.clone(),
                task,
            },
        );
        self.sync_session_registry().await;

        Ok(HostedSessionHandle {
            session_id,
            ipc_endpoint,
            host,
        })
    }

    /// Unregisters a hosted Harness session, stops its IPC listener, and updates the discovery snapshot.
    pub async fn unhost_session(&self, session_id: &SessionId) -> Result<bool, UnifiedDaemonError> {
        let Some(mgr) = self.harness.as_ref() else {
            return Err(UnifiedDaemonError::HarnessDisabled(self.mode));
        };
        let removed = mgr.remove_session(session_id).await.is_some();
        if let Some(hosted) = self.hosted_listeners.write().await.remove(session_id) {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), hosted.task).await;
        }
        self.sync_session_registry().await;
        Ok(removed)
    }

    /// Builds a serializable discovery snapshot of all hosted sessions (zero secrets).
    pub async fn hosted_sessions_snapshot(&self) -> HostedSessionsSnapshot {
        let sessions = self
            .list_hosted_sessions()
            .await
            .into_iter()
            .map(|info| HostedSessionRecord {
                session_id: info.summary.session_id.as_str().to_owned(),
                status: info.summary.status,
                head_seq: info.summary.head_seq,
                attached_clients: info.summary.attached_clients,
                pending_hitl_count: info.summary.pending_hitl_count,
                ipc_target: info.ipc_endpoint.map(|ep| ep.to_target_string()),
            })
            .collect();
        HostedSessionsSnapshot {
            schema_version: HOSTED_SESSIONS_SCHEMA_VERSION,
            pid: std::process::id(),
            mode: self.mode.as_str().to_owned(),
            gateway_control_port: self.gateway_ports().map(|p| p.control),
            sessions,
        }
    }

    /// Returns the configured session discovery snapshot file path, if enabled.
    #[must_use]
    pub fn session_registry_path(&self) -> Option<&Path> {
        self.session_registry_path.as_deref()
    }

    /// Rewrites the discovery snapshot file if `session_registry_path` is configured.
    pub async fn sync_session_registry(&self) {
        let Some(path) = self.session_registry_path.as_deref() else {
            return;
        };
        let snapshot = self.hosted_sessions_snapshot().await;
        if let Err(err) = snapshot.write_atomic(path) {
            tracing::warn!(path = %path.display(), error = %err, "failed syncing qioqiod session registry");
        }
    }

    /// Returns the local IPC endpoint bound for `session_id`, if any.
    pub async fn resolve_session_endpoint(&self, session_id: &SessionId) -> Option<IpcEndpoint> {
        self.hosted_listeners
            .read()
            .await
            .get(session_id)
            .map(|h| h.endpoint.clone())
    }

    /// Lists all active Harness sessions alongside their bound local IPC endpoints.
    pub async fn list_hosted_sessions(&self) -> Vec<HostedSessionInfo> {
        let Some(mgr) = self.harness.as_ref() else {
            return Vec::new();
        };
        let summaries = mgr.list_sessions().await;
        let listeners = self.hosted_listeners.read().await;
        summaries
            .into_iter()
            .map(|summary| {
                let ipc_endpoint = listeners
                    .get(&summary.session_id)
                    .map(|l| l.endpoint.clone());
                HostedSessionInfo {
                    summary,
                    ipc_endpoint,
                }
            })
            .collect()
    }

    #[must_use]
    pub fn gateway_ports(&self) -> Option<ResolvedPorts> {
        self.gateway.as_ref().map(|g| g.ports)
    }

    #[must_use]
    pub fn gateway_runtime(&self) -> Option<&Arc<DaemonRuntime>> {
        self.gateway.as_ref().map(|g| &g.runtime)
    }

    #[must_use]
    pub fn remote_hub_addr(&self) -> Option<SocketAddr> {
        self.remote_hub.as_ref().map(|h| h.addr)
    }

    #[must_use]
    pub fn remote_hub_state(&self) -> Option<&Arc<RemoteHubState>> {
        self.remote_hub.as_ref().map(|h| &h.state)
    }

    /// Requests asynchronous graceful shutdown of active subsystems.
    pub fn request_shutdown(&self) {
        if let Some(gw) = &self.gateway {
            gw.runtime.request_shutdown();
        }
    }

    /// Waits until an internal shutdown request (such as `POST /api/shutdown`) fires on the
    /// Gateway runtime. In `HarnessOnly` mode (no Gateway), pends until external signal.
    pub async fn wait_for_shutdown_request(&self) {
        let Some(gw) = &self.gateway else {
            std::future::pending::<()>().await;
            return;
        };
        let mut rx = gw.runtime.subscribe_shutdown();
        if *rx.borrow() {
            return;
        }
        let _ = rx.changed().await;
    }

    /// Gracefully shuts down all active subsystems and returns the gateway exit code (`0` if not active).
    pub async fn shutdown(mut self) -> Result<i32, UnifiedDaemonError> {
        if let Some(hub) = self.remote_hub.take() {
            hub.state.trigger_shutdown();
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), hub.join).await;
        }
        if let Some(harness) = self.harness.take() {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                harness.shutdown_all(),
            )
            .await;
        }
        let listeners: Vec<HostedListener> = {
            let mut guard = self.hosted_listeners.write().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for hosted in listeners {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), hosted.task).await;
        }
        if let Some(path) = self.session_registry_path.as_deref() {
            let empty = HostedSessionsSnapshot {
                schema_version: HOSTED_SESSIONS_SCHEMA_VERSION,
                pid: std::process::id(),
                mode: self.mode.as_str().to_owned(),
                gateway_control_port: None,
                sessions: Vec::new(),
            };
            let _ = empty.write_atomic(path);
        }
        if let Some(gw) = self.gateway.take() {
            gw.runtime.request_shutdown();
            match tokio::time::timeout(std::time::Duration::from_secs(10), gw.join).await {
                Ok(joined) => {
                    let code = joined
                        .map_err(|e| UnifiedDaemonError::GatewayTaskJoin(e.to_string()))??;
                    return Ok(code);
                }
                Err(_) => {
                    tracing::warn!("gateway shutdown exceeded 10s deadline; exiting qioqiod");
                    return Ok(0);
                }
            }
        }
        Ok(0)
    }
}
