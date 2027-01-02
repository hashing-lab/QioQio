//! QioQio v0.8 unified daemon composition root (`qioqiod`).
//!
//! Co-hosts the Harness multi-session host ([`qioqio_daemon::MultiSessionManager`]),
//! durable session manifest recovery, SQLite WAL Mission Queue, optional Cloud Web Worker mount,
//! and the Gateway control/data-plane runtime ([`qioqio_gateway_daemon`]) inside a single process.

pub mod cloud_worker_mount;
pub mod manifest;

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use qioqio_core::{
    EventId, JsonlTreeEventLog, SessionId, SessionStatus, probe_active_session_owner,
};
use qioqio_daemon::{
    AttachmentRef, BackendNotification, ClientFrame, CloudTasksProvider, DaemonCompactOutcome,
    DaemonError as HarnessDaemonError, DaemonHostConfig, DaemonSessionBackend, DaemonSessionHost,
    DefaultSecretRedactor, HOSTED_SESSIONS_SCHEMA_VERSION, HostedSessionRecord,
    HostedSessionsSnapshot, IpcEndpoint, IpcListener, ManagedSessionSummary, MissionControlHandler,
    MissionQueueStore, MissionScheduler, MultiSessionManager, PROTOCOL_VERSION, PendingHitlItem,
    RemoteHubConfig, RemoteHubServer, RemoteHubState, SchedulerControlAdapter, ServerFrame,
    SessionContextSnapshot, SessionStatusSnapshot, async_trait, decode_server_frame,
    encode_client_frame, read_ndjson_line,
};
use qioqio_gateway_daemon::{
    DaemonError as GatewayDaemonError, DaemonRuntime, ResolvedPorts, ServeOptions,
    start_runtime as start_gateway_runtime,
};
pub use qioqio_gateway_daemon::schedules::tick_due_schedules_once;
use thiserror::Error;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, RwLock, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

pub use cloud_worker_mount::{
    CloudWorkerMountConfig, DefaultCloudWorkerMount, ProcessMissionUnitExecutor,
    default_cloud_worker_data_dir,
};
pub use manifest::{
    HOSTED_MANIFEST_SCHEMA_VERSION, HostedSessionManifest, HostedSessionManifestEntry,
    PersistedSessionLifecycleState, default_session_manifest_path,
    derive_manifest_path_from_registry,
};

/// Which subsystems [`UnifiedDaemonRuntime`] activates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubsystemMode {
    #[default]
    Unified,
    HarnessOnly,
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
    /// Optional path to atomically publish [`HostedSessionsSnapshot`] for local clients.
    pub session_registry_path: Option<PathBuf>,
    /// Optional loopback HTTP+WebSocket Remote Hub bind (default OFF).
    pub remote_hub_bind: Option<SocketAddr>,
}

/// Extended startup options for [`UnifiedDaemonRuntime::start_with_extensions`].
#[derive(Clone, Default)]
pub struct UnifiedDaemonExtensions {
    /// Optional durable manifest override (`$QIOQIO_HOME/run/qioqiod-sessions.manifest.json`).
    pub session_manifest_path: Option<PathBuf>,
    /// Optional Mission Queue SQLite WAL path (`$QIOQIO_HOME/missions.db`).
    pub missions_db_path: Option<PathBuf>,
    /// Optional custom session recovery factory (defaults to [`DefaultStdioRecoveryFactory`]).
    pub recovery_factory: Option<Arc<dyn SessionRecoveryFactory>>,
    /// Optional isolated Cloud Web Worker HTTP/MCP bind address (e.g. `127.0.0.1:18086`).
    pub cloud_worker_bind: Option<SocketAddr>,
    /// Optional Cloud Web Worker mount hook implemented by `cloud_worker_mount.rs`.
    pub cloud_worker_mount: Option<Arc<dyn CloudWorkerMount>>,
    /// Optional MissionControl handler wired into hosted sessions.
    pub mission_control_handler: Option<Arc<dyn MissionControlHandler>>,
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

    #[error("recovery error: {0}")]
    Recovery(String),

    #[error("cloud worker mount error: {0}")]
    CloudWorker(String),
}

/// Summary of startup session recovery from [`HostedSessionManifest`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionRecoveryReport {
    pub recovered: Vec<SessionId>,
    pub conflict_skipped: Vec<SessionId>,
    pub invalid_skipped: Vec<SessionId>,
}

/// Context passed into [`CloudWorkerMount::mount`] to attach `:18086` cleanly.
#[derive(Clone)]
pub struct CloudWorkerMountContext {
    pub bind_addr: SocketAddr,
    pub mission_store: Arc<MissionQueueStore>,
    pub multi_session: Option<Arc<MultiSessionManager>>,
    pub mission_scheduler: Arc<RwLock<Option<Arc<MissionScheduler>>>>,
}

/// Running handle returned by [`CloudWorkerMount::mount`].
pub struct MountedCloudWorker {
    pub local_addr: SocketAddr,
    pub tasks_provider: CloudTasksProvider,
    pub shutdown_tx: watch::Sender<bool>,
    pub join: JoinHandle<Result<(), String>>,
}

/// Pluggable mount hook allowing Wave 2 (`cloud_worker_mount.rs`) to serve Cloud Web Worker
/// on `:18086` without editing `crates/qioqiod/src/lib.rs`.
#[async_trait]
pub trait CloudWorkerMount: Send + Sync {
    async fn mount(
        &self,
        ctx: CloudWorkerMountContext,
    ) -> Result<MountedCloudWorker, UnifiedDaemonError>;
}

/// Recovery factory restoring a persisted [`HostedSessionManifestEntry`] into a live backend.
#[async_trait]
pub trait SessionRecoveryFactory: Send + Sync {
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
        UnifiedDaemonError,
    >;
}

/// Default production [`SessionRecoveryFactory`] spawning `qioqio-harness daemon --stdio`.
#[derive(Clone, Debug, Default)]
pub struct DefaultStdioRecoveryFactory {
    pub harness_binary: Option<PathBuf>,
}

impl DefaultStdioRecoveryFactory {
    #[must_use]
    pub fn with_binary(path: impl Into<PathBuf>) -> Self {
        Self {
            harness_binary: Some(path.into()),
        }
    }

    fn resolve_binary(&self) -> PathBuf {
        if let Some(bin) = &self.harness_binary {
            return bin.clone();
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join(if cfg!(windows) {
                "qioqio-harness.exe"
            } else {
                "qioqio-harness"
            });
            if sibling.is_file() {
                return sibling;
            }
        }
        PathBuf::from("qioqio-harness")
    }
}

#[async_trait]
impl SessionRecoveryFactory for DefaultStdioRecoveryFactory {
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
        UnifiedDaemonError,
    > {
        let bin = self.resolve_binary();
        let (backend, notify_rx) = StdioDaemonProcessBackend::spawn(&bin, entry).await?;
        let ipc = match entry.ipc_target_hint.as_deref() {
            Some(raw) if !raw.trim().is_empty() => IpcEndpoint::from_target_string(raw),
            _ => IpcEndpoint::default_for_session(&entry.session_id)?,
        };
        Ok((backend, notify_rx, DaemonHostConfig::default(), ipc))
    }
}

type RpcWaiter = oneshot::Sender<Result<ServerFrame, HarnessDaemonError>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingRpcKind {
    Compact,
    Pause,
    Resume,
}

struct PendingRpc {
    id: u64,
    kind: PendingRpcKind,
    tx: RpcWaiter,
}

struct StdioBackendState {
    status: SessionStatus,
    head_event_id: Option<EventId>,
    pending_hitl: HashMap<String, PendingHitlItem>,
    context: SessionContextSnapshot,
    compaction_capability: qioqio_daemon::SessionCapability,
}

/// [`DaemonSessionBackend`] bridging a child `qioqio-harness daemon --stdio` subprocess.
pub(crate) fn count_persisted_jsonl_lines(path: &Path) -> u64 {
    let Ok(bytes) = std::fs::read(path) else {
        return 0;
    };
    bytes
        .split(|&b| b == b'\n')
        .filter(|line| line.iter().any(|&b| !b.is_ascii_whitespace()))
        .count() as u64
}

pub struct StdioDaemonProcessBackend {
    session_id: SessionId,
    events_log_path: PathBuf,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Option<Child>>,
    state: RwLock<StdioBackendState>,
    waiters: Mutex<VecDeque<PendingRpc>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
}

impl StdioDaemonProcessBackend {
    /// Spawns `harness_binary daemon --stdio --session-dir ... --resume ...` and completes
    /// the NDJSON `Hello`/`Welcome` handshake.
    pub async fn spawn(
        harness_binary: &Path,
        entry: &HostedSessionManifestEntry,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<BackendNotification>), UnifiedDaemonError> {
        let mut cmd = Command::new(harness_binary);
        cmd.arg("daemon")
            .arg("--stdio")
            .arg("--workdir")
            .arg(&entry.workdir)
            .arg("--session-dir")
            .arg(&entry.session_dir)
            .arg("--resume")
            .arg(&entry.canonical_events_log)
            .arg("--profile")
            .arg(&entry.profile_name)
            .arg("--session-id")
            .arg(&entry.session_id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|err| {
            UnifiedDaemonError::Recovery(format!(
                "failed spawning '{}': {err}",
                harness_binary.display()
            ))
        })?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| UnifiedDaemonError::Recovery("child missing stdin".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| UnifiedDaemonError::Recovery("child missing stdout".to_owned()))?;

        let initial_persisted = count_persisted_jsonl_lines(Path::new(&entry.canonical_events_log));
        let hello = encode_client_frame(&ClientFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            auth_token: None,
            client_os: std::env::consts::OS.to_owned(),
            subscribe_from_seq: initial_persisted,
        })?;
        stdin
            .write_all(hello.as_bytes())
            .await
            .map_err(HarnessDaemonError::Io)?;
        stdin.flush().await.map_err(HarnessDaemonError::Io)?;

        let mut reader = BufReader::new(stdout);
        let handshake_res: Result<(SessionId, SessionStatusSnapshot), UnifiedDaemonError> =
            match tokio::time::timeout(
                std::time::Duration::from_secs(15),
                read_ndjson_line(&mut reader, qioqio_daemon::MAX_FRAME_BYTES),
            )
            .await
            {
                Ok(Ok(Some(welcome_line))) => match decode_server_frame(&welcome_line)? {
                    ServerFrame::Welcome {
                        session_id,
                        status_snapshot,
                        ..
                    } => Ok((session_id, status_snapshot)),
                    ServerFrame::Error { code, message } => Err(UnifiedDaemonError::Recovery(
                        format!("child handshake failed ({code}): {message}"),
                    )),
                    other => Err(UnifiedDaemonError::Recovery(format!(
                        "unexpected child handshake frame: {other:?}"
                    ))),
                },
                Ok(Ok(None)) => Err(HarnessDaemonError::TransportClosed.into()),
                Ok(Err(err)) => Err(err.into()),
                Err(_) => Err(UnifiedDaemonError::Recovery(
                    "child handshake timed out after 15s".to_owned(),
                )),
            };
        let (session_id, status_snapshot) = match handshake_res {
            Ok(pair) => pair,
            Err(err) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(err);
            }
        };

        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let backend = Arc::new(Self {
            session_id,
            events_log_path: PathBuf::from(&entry.canonical_events_log),
            stdin: Mutex::new(stdin),
            child: Mutex::new(Some(child)),
            state: RwLock::new(StdioBackendState {
                status: status_snapshot.status,
                head_event_id: status_snapshot.head_event_id,
                pending_hitl: HashMap::new(),
                context: SessionContextSnapshot {
                    active_context_tokens_est: status_snapshot.active_context_tokens_est,
                    last_input_tokens: status_snapshot.last_input_tokens,
                    last_turn_input_tokens: status_snapshot.last_turn_input_tokens,
                    context_limit_tokens: status_snapshot.context_limit_tokens,
                },
                compaction_capability: status_snapshot.compaction_capability,
            }),
            waiters: Mutex::new(VecDeque::new()),
            reader_task: Mutex::new(None),
        });

        // Hold a Weak reference in reader_task so `StdioDaemonProcessBackend` never leaks via an
        // Arc cycle; on EOF/exit drain all pending RPC waiters so callers fail fast.
        let weak_backend = Arc::downgrade(&backend);
        let join = tokio::spawn(async move {
            while let Ok(Some(line)) =
                read_ndjson_line(&mut reader, qioqio_daemon::MAX_FRAME_BYTES).await
            {
                let Some(loop_backend) = weak_backend.upgrade() else {
                    break;
                };
                let Ok(frame) = decode_server_frame(&line) else {
                    continue;
                };
                loop_backend.handle_server_frame(frame, &notify_tx).await;
            }
            if let Some(loop_backend) = weak_backend.upgrade() {
                let mut waiters = loop_backend.waiters.lock().await;
                while let Some(entry) = waiters.pop_front() {
                    let _ = entry.tx.send(Err(HarnessDaemonError::TransportClosed));
                }
            }
        });
        *backend.reader_task.lock().await = Some(join);

        Ok((backend, notify_rx))
    }

    async fn handle_server_frame(
        &self,
        frame: ServerFrame,
        notify_tx: &mpsc::UnboundedSender<BackendNotification>,
    ) {
        match frame {
            ServerFrame::EventDelta { event, .. } => {
                self.state.write().await.head_event_id = Some(event.id.clone());
                let _ = notify_tx.send(BackendNotification::Event(event));
            }
            ServerFrame::PendingHitl {
                request_id,
                prompt,
                high_risk_reason,
                options,
                default_option,
                high_risk,
                is_ask_user,
            } => {
                let item = PendingHitlItem {
                    request_id: request_id.clone(),
                    prompt,
                    high_risk_reason,
                    options,
                    default_option,
                    high_risk,
                    is_ask_user,
                };
                self.state
                    .write()
                    .await
                    .pending_hitl
                    .insert(request_id, item.clone());
                let _ = notify_tx.send(BackendNotification::PendingHitl(item));
            }
            ServerFrame::ActionableAlert {
                kind,
                message,
                options,
            } => {
                let _ = notify_tx.send(BackendNotification::ActionableAlert {
                    kind,
                    message,
                    options,
                });
            }
            ServerFrame::StatusUpdate { status_snapshot } => {
                let status = status_snapshot.status;
                self.apply_status_snapshot(&status_snapshot).await;
                let _ = notify_tx.send(BackendNotification::StatusChanged(status));
                let expected_kind = match status {
                    SessionStatus::Paused => Some(PendingRpcKind::Pause),
                    SessionStatus::Active => Some(PendingRpcKind::Resume),
                    _ => None,
                };
                if let Some(kind) = expected_kind {
                    self.resolve_matching_waiter(
                        kind,
                        Ok(ServerFrame::StatusUpdate { status_snapshot }),
                    )
                    .await;
                }
            }
            reply @ ServerFrame::CompactResult(_) => {
                self.resolve_matching_waiter(PendingRpcKind::Compact, Ok(reply))
                    .await;
            }
            reply @ ServerFrame::Error { .. } => {
                self.resolve_front_waiter(Ok(reply)).await;
            }
            _ => {}
        }
    }

    async fn apply_status_snapshot(&self, snap: &SessionStatusSnapshot) {
        let mut st = self.state.write().await;
        st.status = snap.status;
        if snap.head_event_id.is_some() {
            st.head_event_id = snap.head_event_id.clone();
        }
        st.compaction_capability = snap.compaction_capability;
        st.context = SessionContextSnapshot {
            active_context_tokens_est: snap.active_context_tokens_est,
            last_input_tokens: snap.last_input_tokens,
            last_turn_input_tokens: snap.last_turn_input_tokens,
            context_limit_tokens: snap.context_limit_tokens,
        };
    }

    async fn resolve_matching_waiter(
        &self,
        kind: PendingRpcKind,
        res: Result<ServerFrame, HarnessDaemonError>,
    ) {
        let mut guard = self.waiters.lock().await;
        if let Some(pos) = guard.iter().position(|w| w.kind == kind)
            && let Some(entry) = guard.remove(pos)
        {
            let _ = entry.tx.send(res);
        }
    }

    async fn resolve_front_waiter(&self, res: Result<ServerFrame, HarnessDaemonError>) {
        if let Some(entry) = self.waiters.lock().await.pop_front() {
            let _ = entry.tx.send(res);
        }
    }

    async fn send_frame(&self, frame: &ClientFrame) -> Result<(), HarnessDaemonError> {
        let encoded = encode_client_frame(frame)?;
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(encoded.as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn send_rpc(
        &self,
        kind: PendingRpcKind,
        frame: &ClientFrame,
    ) -> Result<ServerFrame, HarnessDaemonError> {
        static RPC_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let rpc_id = RPC_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            self.waiters
                .lock()
                .await
                .push_back(PendingRpc { id: rpc_id, kind, tx });
            if let Err(err) = self.send_frame(frame).await {
                let mut guard = self.waiters.lock().await;
                if let Some(pos) = guard.iter().position(|w| w.id == rpc_id) {
                    let _ = guard.remove(pos);
                }
                return Err(err);
            }
        }
        let timeout_secs = if kind == PendingRpcKind::Compact { 120 } else { 15 };
        match tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(HarnessDaemonError::TransportClosed),
            Err(_) => {
                let mut guard = self.waiters.lock().await;
                if let Some(pos) = guard.iter().position(|w| w.id == rpc_id) {
                    let _ = guard.remove(pos);
                }
                Err(HarnessDaemonError::Timeout("stdio child rpc timeout".to_owned()))
            }
        }
    }
}

#[async_trait]
impl DaemonSessionBackend for StdioDaemonProcessBackend {
    fn session_id(&self) -> SessionId {
        self.session_id.clone()
    }

    async fn status(&self) -> SessionStatus {
        self.state.read().await.status
    }

    async fn head_event_id(&self) -> Option<EventId> {
        self.state.read().await.head_event_id.clone()
    }

    async fn pending_hitl(&self) -> Vec<PendingHitlItem> {
        let mut items: Vec<PendingHitlItem> = self
            .state
            .read()
            .await
            .pending_hitl
            .values()
            .cloned()
            .collect();
        items.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        items
    }

    async fn submit_follow_up(
        &self,
        prompt: String,
        attachments: Vec<AttachmentRef>,
    ) -> Result<(), HarnessDaemonError> {
        self.send_frame(&ClientFrame::FollowUp {
            prompt,
            attachments,
        })
        .await
    }

    async fn submit_steer(
        &self,
        target_agent: Option<String>,
        message: String,
    ) -> Result<(), HarnessDaemonError> {
        self.send_frame(&ClientFrame::Steer {
            target_agent,
            message,
        })
        .await
    }

    async fn submit_hitl_decision(
        &self,
        request_id: String,
        approved: bool,
        user_input: Option<String>,
    ) -> Result<(), HarnessDaemonError> {
        self.state.write().await.pending_hitl.remove(&request_id);
        self.send_frame(&ClientFrame::HitlDecision {
            request_id,
            approved,
            user_input,
        })
        .await
    }

    async fn cancel_current_turn(&self, target_agent: Option<String>) -> Result<(), HarnessDaemonError> {
        self.send_frame(&ClientFrame::CancelCurrentTurn { target_agent })
            .await
    }

    async fn rewind(&self, target_event_id: EventId, include_workspace: bool) -> Result<(), HarnessDaemonError> {
        self.send_frame(&ClientFrame::Rewind {
            target_event_id: target_event_id.as_str().to_owned(),
            include_workspace,
        })
        .await
    }

    async fn compact(
        &self,
        target_tokens: Option<usize>,
        keep_recent: Option<usize>,
        request_id: Option<String>,
    ) -> Result<DaemonCompactOutcome, HarnessDaemonError> {
        match self
            .send_rpc(
                PendingRpcKind::Compact,
                &ClientFrame::Compact {
                    target_tokens,
                    keep_recent,
                    request_id,
                },
            )
            .await?
        {
            ServerFrame::CompactResult(out) => Ok(out),
            ServerFrame::Error { message, .. } => Err(HarnessDaemonError::Backend(message)),
            other => Err(HarnessDaemonError::Protocol(format!(
                "unexpected compact reply: {other:?}"
            ))),
        }
    }

    async fn compaction_capability(&self) -> qioqio_daemon::SessionCapability {
        self.state.read().await.compaction_capability
    }

    async fn context_snapshot(&self) -> SessionContextSnapshot {
        self.state.read().await.context.clone()
    }

    async fn pause(&self, release_lock: bool) -> Result<(), HarnessDaemonError> {
        match self
            .send_rpc(PendingRpcKind::Pause, &ClientFrame::Pause { release_lock })
            .await?
        {
            ServerFrame::StatusUpdate { .. } => Ok(()),
            ServerFrame::Error { message, .. } => Err(HarnessDaemonError::Backend(message)),
            other => Err(HarnessDaemonError::Protocol(format!(
                "unexpected pause reply: {other:?}"
            ))),
        }
    }

    async fn resume(&self) -> Result<(), HarnessDaemonError> {
        match self
            .send_rpc(PendingRpcKind::Resume, &ClientFrame::Resume)
            .await? {
            ServerFrame::StatusUpdate { .. } => Ok(()),
            ServerFrame::Error { message, .. } => Err(HarnessDaemonError::Backend(message)),
            other => Err(HarnessDaemonError::Protocol(format!(
                "unexpected resume reply: {other:?}"
            ))),
        }
    }

    async fn shutdown(&self) -> Result<(), HarnessDaemonError> {
        let _ = self.send_frame(&ClientFrame::ShutdownDaemon).await;
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await;
            let _ = child.kill().await;
        }
        if let Some(task) = self.reader_task.lock().await.take() {
            task.abort();
        }
        Ok(())
    }

    fn event_log_path(&self) -> Option<PathBuf> {
        Some(self.events_log_path.clone())
    }
}

impl Drop for StdioDaemonProcessBackend {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.reader_task.try_lock()
            && let Some(task) = guard.take()
        {
            task.abort();
        }
    }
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
    session_manifest_path: Option<PathBuf>,
    manifest: RwLock<HostedSessionManifest>,
    recovery_factory: Arc<dyn SessionRecoveryFactory>,
    mission_store: Option<Arc<MissionQueueStore>>,
    mission_scheduler: Arc<RwLock<Option<Arc<MissionScheduler>>>>,
    mission_control_handler: Option<Arc<dyn MissionControlHandler>>,
    cloud_worker: Option<MountedCloudWorker>,
}

impl UnifiedDaemonRuntime {
    /// Starts the requested QioQio subsystems with default extensions.
    pub async fn start(options: UnifiedDaemonOptions) -> Result<Self, UnifiedDaemonError> {
        Self::start_with_extensions(options, UnifiedDaemonExtensions::default()).await
    }

    /// Starts QioQio subsystems with explicit manifest, Mission Queue, recovery factory, and
    /// Cloud Web Worker mount extensions.
    pub async fn start_with_extensions(
        options: UnifiedDaemonOptions,
        extensions: UnifiedDaemonExtensions,
    ) -> Result<Self, UnifiedDaemonError> {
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

        let session_manifest_path = extensions.session_manifest_path.or_else(|| {
            options
                .session_registry_path
                .as_deref()
                .map(derive_manifest_path_from_registry)
        });
        let initial_manifest = session_manifest_path
            .as_deref()
            .filter(|p| p.exists())
            .and_then(|p| HostedSessionManifest::read_from_path(p).ok())
            .unwrap_or_default();

        let missions_db_path = extensions.missions_db_path.or_else(|| {
            extensions.cloud_worker_mount.as_ref().map(|_| {
                session_manifest_path
                    .as_deref()
                    .and_then(Path::parent)
                    .and_then(Path::parent)
                    .map(|p| p.join("missions.db"))
                    .unwrap_or_else(|| qioqio_daemon::default_missions_db_path(None, None))
            })
        });
        let mission_store = match missions_db_path {
            Some(path) => Some(Arc::new(MissionQueueStore::open(path)?)),
            None => None,
        };

        let recovery_factory = extensions
            .recovery_factory
            .unwrap_or_else(|| Arc::new(DefaultStdioRecoveryFactory::default()));

        let mission_scheduler = Arc::new(RwLock::new(None));
        let cloud_worker = if let Some(mount) = extensions.cloud_worker_mount {
            let store = match mission_store.as_ref() {
                Some(s) => Arc::clone(s),
                None => Arc::new(MissionQueueStore::open(
                    qioqio_daemon::default_missions_db_path(None, None),
                )?),
            };
            let bind_addr = extensions
                .cloud_worker_bind
                .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 18086)));
            Some(
                mount
                    .mount(CloudWorkerMountContext {
                        bind_addr,
                        mission_store: store,
                        multi_session: harness.clone(),
                        mission_scheduler: Arc::clone(&mission_scheduler),
                    })
                    .await?,
            )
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
            session_manifest_path,
            manifest: RwLock::new(initial_manifest),
            recovery_factory,
            mission_store,
            mission_scheduler,
            mission_control_handler: extensions.mission_control_handler,
            cloud_worker,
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

    #[must_use]
    pub fn mission_store(&self) -> Option<&Arc<MissionQueueStore>> {
        self.mission_store.as_ref()
    }

    #[must_use]
    pub fn mission_scheduler(&self) -> Option<Arc<MissionScheduler>> {
        self.mission_scheduler
            .try_read()
            .ok()
            .and_then(|g| g.clone())
    }

    #[must_use]
    pub fn mission_scheduler_handle(&self) -> &Arc<RwLock<Option<Arc<MissionScheduler>>>> {
        &self.mission_scheduler
    }

    #[must_use]
    pub fn cloud_worker_addr(&self) -> Option<SocketAddr> {
        self.cloud_worker.as_ref().map(|c| c.local_addr)
    }

    #[must_use]
    pub fn cloud_tasks_provider(&self) -> Option<&CloudTasksProvider> {
        self.cloud_worker.as_ref().map(|c| &c.tasks_provider)
    }

    /// Attaches a [`MissionScheduler`] and wires its [`MissionControlHandler`] adapter.
    pub fn register_mission_scheduler(&mut self, scheduler: Arc<MissionScheduler>) {
        self.mission_control_handler = Some(Arc::new(SchedulerControlAdapter::new(Arc::clone(
            &scheduler,
        ))));
        if let Ok(mut guard) = self.mission_scheduler.try_write() {
            *guard = Some(scheduler);
        } else {
            let slot = Arc::clone(&self.mission_scheduler);
            tokio::spawn(async move {
                *slot.write().await = Some(scheduler);
            });
        }
    }

    /// Mounts an isolated Cloud Web Worker endpoint on `bind_addr` (e.g. `127.0.0.1:18086`).
    pub async fn mount_cloud_worker(
        &mut self,
        bind_addr: SocketAddr,
        mount: Arc<dyn CloudWorkerMount>,
    ) -> Result<SocketAddr, UnifiedDaemonError> {
        let store = match self.mission_store.as_ref() {
            Some(s) => Arc::clone(s),
            None => {
                let s = Arc::new(MissionQueueStore::open(
                    qioqio_daemon::default_missions_db_path(None, None),
                )?);
                self.mission_store = Some(Arc::clone(&s));
                s
            }
        };
        let mounted = mount
            .mount(CloudWorkerMountContext {
                bind_addr,
                mission_store: store,
                multi_session: self.harness.clone(),
                mission_scheduler: Arc::clone(&self.mission_scheduler),
            })
            .await?;
        let addr = mounted.local_addr;
        self.cloud_worker = Some(mounted);
        Ok(addr)
    }

    /// Validates `events.jsonl` + `.head`, probes `SessionWriteLock` (fail-closed `conflict_skipped`
    /// when held by another writer), and restores persisted `Active | Paused | Suspended` sessions.
    pub async fn recover_persisted_sessions(
        &self,
    ) -> Result<SessionRecoveryReport, UnifiedDaemonError> {
        if !self.mode.runs_harness() {
            return Err(UnifiedDaemonError::HarnessDisabled(self.mode));
        }
        let entries = self.manifest.read().await.sessions.clone();
        let mut report = SessionRecoveryReport::default();

        for mut entry in entries {
            if !entry.lifecycle_state.is_recoverable() {
                continue;
            }
            let log_path = PathBuf::from(&entry.canonical_events_log);
            if !log_path.is_file() {
                tracing::warn!(
                    session_id = %entry.session_id,
                    path = %log_path.display(),
                    "skipping recovery for missing events.jsonl"
                );
                entry.lifecycle_state = PersistedSessionLifecycleState::Failed;
                entry.updated_at_ms = manifest::now_ms();
                self.manifest.write().await.upsert(entry.clone());
                report
                    .invalid_skipped
                    .push(SessionId::from_string(&entry.session_id));
                continue;
            }
            if let Err(err) = JsonlTreeEventLog::open_read_only(&log_path) {
                tracing::warn!(
                    session_id = %entry.session_id,
                    error = %err,
                    "skipping recovery for invalid events.jsonl / .head lineage"
                );
                entry.lifecycle_state = PersistedSessionLifecycleState::Failed;
                entry.updated_at_ms = manifest::now_ms();
                self.manifest.write().await.upsert(entry.clone());
                report
                    .invalid_skipped
                    .push(SessionId::from_string(&entry.session_id));
                continue;
            }
            if let Some(owner) = probe_active_session_owner(&log_path) {
                tracing::warn!(
                    session_id = %entry.session_id,
                    owner_pid = owner.pid,
                    owner_kind = %owner.owner_kind,
                    "conflict_skipped: another process holds SessionWriteLock"
                );
                entry.lifecycle_state = PersistedSessionLifecycleState::ConflictSkipped;
                entry.updated_at_ms = manifest::now_ms();
                self.manifest.write().await.upsert(entry.clone());
                report
                    .conflict_skipped
                    .push(SessionId::from_string(&entry.session_id));
                continue;
            }

            let (backend, notifications, mut host_config, ipc_endpoint) =
                match self.recovery_factory.recover_session(&entry).await {
                    Ok(parts) => parts,
                    Err(err) => {
                        tracing::warn!(
                            session_id = %entry.session_id,
                            error = %err,
                            "skipping session recovery after backend spawn failure"
                        );
                        entry.lifecycle_state = PersistedSessionLifecycleState::Failed;
                        entry.updated_at_ms = manifest::now_ms();
                        self.manifest.write().await.upsert(entry.clone());
                        report
                            .invalid_skipped
                            .push(SessionId::from_string(&entry.session_id));
                        continue;
                    }
                };
            if host_config.mission_control.is_none() {
                host_config.mission_control = self.mission_control_handler.clone();
            }
            if host_config.workdir.is_none() && !entry.workdir.trim().is_empty() {
                host_config.workdir = Some(PathBuf::from(&entry.workdir));
            }
            if host_config.profile_name.is_none() && !entry.profile_name.trim().is_empty() {
                host_config.profile_name = Some(entry.profile_name.clone());
            }
            let handle = match self
                .host_session(backend, notifications, host_config, ipc_endpoint)
                .await
            {
                Ok(h) => h,
                Err(err) => {
                    tracing::warn!(
                        session_id = %entry.session_id,
                        error = %err,
                        "skipping session recovery after IPC host registration failure"
                    );
                    entry.lifecycle_state = PersistedSessionLifecycleState::Failed;
                    entry.updated_at_ms = manifest::now_ms();
                    self.manifest.write().await.upsert(entry.clone());
                    report
                        .invalid_skipped
                        .push(SessionId::from_string(&entry.session_id));
                    continue;
                }
            };
            entry.ipc_target_hint = Some(handle.ipc_endpoint.to_target_string());
            entry.lifecycle_state = PersistedSessionLifecycleState::Active;
            entry.updated_at_ms = manifest::now_ms();
            self.manifest.write().await.upsert(entry);
            report.recovered.push(handle.session_id);
        }

        let scheduler_opt = self.mission_scheduler.read().await.clone();
        if let Some(scheduler) = scheduler_opt
            && let Err(err) = scheduler.recover_interrupted_missions().await
        {
            tracing::warn!(error = %err, "failed recovering interrupted missions");
        }
        self.persist_manifest().await;
        self.sync_session_registry().await;
        Ok(report)
    }

    /// Upserts a structural session record into the durable manifest (zero secrets).
    pub async fn record_session_manifest(&self, entry: HostedSessionManifestEntry) {
        self.manifest.write().await.upsert(entry);
        self.persist_manifest().await;
    }

    async fn persist_manifest(&self) {
        let Some(path) = self.session_manifest_path.as_deref() else {
            return;
        };
        let snapshot = self.manifest.read().await.clone();
        if let Err(err) = snapshot.write_atomic(path) {
            tracing::warn!(path = %path.display(), error = %err, "failed persisting qioqiod session manifest");
        }
    }

    /// Registers a Harness session under unique ownership and exposes it on `ipc_endpoint`.
    pub async fn host_session(
        &self,
        backend: Arc<dyn DaemonSessionBackend>,
        notifications: mpsc::UnboundedReceiver<BackendNotification>,
        mut host_config: DaemonHostConfig,
        ipc_endpoint: IpcEndpoint,
    ) -> Result<HostedSessionHandle, UnifiedDaemonError> {
        let Some(mgr) = self.harness.as_ref() else {
            return Err(UnifiedDaemonError::HarnessDisabled(self.mode));
        };
        if host_config.mission_control.is_none() {
            host_config.mission_control = self.mission_control_handler.clone();
        }
        let workdir_override = host_config
            .workdir
            .as_ref()
            .map(|p| p.display().to_string());
        let profile_override = host_config.profile_name.clone();
        let session_id = backend.session_id();
        let event_log_path = backend.event_log_path();
        let head_event_id = backend.head_event_id().await;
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

        if let Some(log_path) = event_log_path {
            let session_dir = log_path
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let existing_entry = self
                .manifest
                .read()
                .await
                .sessions
                .iter()
                .find(|e| e.session_id == session_id.as_str())
                .cloned();
            let workdir = workdir_override
                .or_else(|| existing_entry.as_ref().map(|e| e.workdir.clone()))
                .unwrap_or_else(|| session_dir.clone());
            let profile_name = profile_override
                .or_else(|| existing_entry.as_ref().map(|e| e.profile_name.clone()))
                .unwrap_or_else(|| "minimal".to_owned());
            let active_mission_id = existing_entry.and_then(|e| e.active_mission_id);
            self.record_session_manifest(HostedSessionManifestEntry {
                session_id: session_id.as_str().to_owned(),
                workdir,
                session_dir,
                canonical_events_log: log_path.display().to_string(),
                profile_name,
                ipc_target_hint: Some(ipc_endpoint.to_target_string()),
                lifecycle_state: PersistedSessionLifecycleState::Active,
                last_head_event_id: head_event_id.map(|id| id.as_str().to_owned()),
                active_mission_id,
                updated_at_ms: manifest::now_ms(),
            })
            .await;
        }
        self.sync_session_registry().await;

        Ok(HostedSessionHandle {
            session_id,
            ipc_endpoint,
            host,
        })
    }

    /// Unregisters a hosted Harness session, stops its IPC listener, and updates discovery/manifest.
    pub async fn unhost_session(&self, session_id: &SessionId) -> Result<bool, UnifiedDaemonError> {
        let Some(mgr) = self.harness.as_ref() else {
            return Err(UnifiedDaemonError::HarnessDisabled(self.mode));
        };
        let removed = mgr.remove_session(session_id).await.is_some();
        if let Some(hosted) = self.hosted_listeners.write().await.remove(session_id) {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), hosted.task).await;
        }
        if removed {
            self.manifest.write().await.remove(session_id.as_str());
            self.persist_manifest().await;
        }
        self.sync_session_registry().await;
        Ok(removed)
    }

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

    #[must_use]
    pub fn session_registry_path(&self) -> Option<&Path> {
        self.session_registry_path.as_deref()
    }

    #[must_use]
    pub fn session_manifest_path(&self) -> Option<&Path> {
        self.session_manifest_path.as_deref()
    }

    pub async fn sync_session_registry(&self) {
        let Some(path) = self.session_registry_path.as_deref() else {
            return;
        };
        let snapshot = self.hosted_sessions_snapshot().await;
        if let Err(err) = snapshot.write_atomic(path) {
            tracing::warn!(path = %path.display(), error = %err, "failed syncing qioqiod session registry");
        }
    }

    pub async fn resolve_session_endpoint(&self, session_id: &SessionId) -> Option<IpcEndpoint> {
        self.hosted_listeners
            .read()
            .await
            .get(session_id)
            .map(|h| h.endpoint.clone())
    }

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

    pub fn request_shutdown(&self) {
        if let Some(gw) = &self.gateway {
            gw.runtime.request_shutdown();
        }
        if let Some(cw) = &self.cloud_worker {
            let _ = cw.shutdown_tx.send(true);
        }
    }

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
        if let Some(cw) = self.cloud_worker.take() {
            let _ = cw.shutdown_tx.send(true);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), cw.join).await;
        }
        if let Some(scheduler) = self.mission_scheduler.write().await.take() {
            scheduler.shutdown().await;
        }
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

/// Ensures `DefaultSecretRedactor` stays exported/referenced cleanly for callers.
#[allow(dead_code)]
fn _default_redactor() -> DefaultSecretRedactor {
    DefaultSecretRedactor::new()
}
