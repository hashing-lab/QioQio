//! Platform-neutral daemon host, local IPC, `ssh://` stdio tunnel, and authenticated WebSocket
//! transport for `qioqio-harness` (`daemon` / `attach` / `detach`).

pub mod backend;
pub mod client;
pub mod cold_replay;
pub mod e2ee;
pub mod error;
pub mod framing;
pub mod ipc;
pub mod llm_tunnel;
pub mod local_session;
pub mod mission;
pub mod multi_session;
pub mod mux;
pub mod protocol;
pub mod relay;
pub mod relay_transport;
pub mod remote_hub;
pub mod remote_ipc;
pub mod remote_protocol;
pub mod room_rewind;
pub mod server;
pub mod server_loop;
pub mod ssh_bootstrap;
pub mod ssh_tunnel;
pub mod turn_creds;
pub mod webhook;
pub mod ws_transport;

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub use async_trait::async_trait;
pub use serde;
pub use serde_json;
pub use backend::{
    BackendNotification, DaemonSessionBackend, HitlResolution, MockSessionBackend, PendingHitlItem,
    RecordedFollowUp, RecordedPause, RecordedRewind, RecordedSteer,
};
pub use client::{AttachedSession, DaemonClient, DetachReceipt, WelcomeInfo};
pub use cold_replay::{count_events_jsonl, count_events_jsonl_sync, read_events_jsonl_range};
pub use e2ee::{E2EE_VERSION, E2eeChannel, E2eeEnvelope, E2eeKeypair, E2eeRole, decode_hex_32};
pub use error::{DaemonError, DaemonResult};
pub use framing::{FrameReader, FrameWriter, NdjsonFrameReader, NdjsonFrameWriter};
pub use ipc::{IpcEndpoint, IpcListener, connect_ipc, format_windows_pipe_name, resolve_unix_socket_path};
pub use llm_tunnel::{
    LlmTunnelClientPolicy, RemoteLlmTunnelBridge, serve_inbound_llm_tunnel_stream,
    spawn_local_llm_tunnel_dispatcher,
};
pub use multi_session::{
    HOSTED_SESSIONS_SCHEMA_VERSION, HostedSessionRecord, HostedSessionsSnapshot,
    ManagedSessionSummary, MultiSessionManager, default_session_registry_path,
};
pub use mux::{
    MUX_BINARY_PROBE, MUX_DATA_CHUNK_BYTES, MUX_DEFAULT_WINDOW, MUX_MAX_BANNER_BYTES,
    MUX_SENTINEL_PREFIX, MuxConnection, MuxIncoming, MuxRole, MuxStream, read_mux_preamble,
    write_mux_preamble,
};
pub use mission::{
    BudgetDebitOutcome, CleanEpochArtifacts, CloudTasksProvider, EnqueueMissionRequest,
    EnqueueUnitRequest, MissionAdvisorHook, MissionControlAction, MissionControlHandler,
    MissionControlIpcServer, MissionControlRequest, MissionEventRecord, MissionNotification,
    MissionQueueConfig,
    MissionQueueStore, MissionRecord, MissionScheduler, MissionSchedulerConfig,
    MissionUnitExecutor, MissionUnitRecord, PauseStateSignal, SchedulerControlAdapter,
    UnitLaunchContext, UnitLaunchMode, UnitRunOutcome, UnitTerminationReason,
    default_mission_control_ipc_endpoint, default_missions_db_path, prepare_clean_epoch_handoff,
};
pub use protocol::{
    AttachmentRef, ClientFrame, CloudWorkerTaskSummary, DaemonCompactOutcome,
    DefaultSecretRedactor, MAX_FRAME_BYTES, MissionStatus, MissionSummarySnapshot,
    MissionUnitSummary, OutboundRedactor, PROTOCOL_VERSION, ServerFrame, SessionCapability,
    SessionContextSnapshot, SessionStatusSnapshot, UnitStatus, constant_time_eq,
    decode_client_frame, decode_server_frame, encode_client_frame, encode_server_frame,
    encode_server_frame_inline, is_valid_explicit_secret, read_ndjson_line,
};
pub use relay::{E2eeRelayPeer, RelayServer, RelayServerConfig, RelayV2Wire};
pub use turn_creds::{
    DEFAULT_TURN_STUN_PORT, DEFAULT_TURN_TLS_PORT, DEFAULT_TURN_TTL_SECS, IceServerConfig,
    TurnRestConfig,
};
pub use relay_transport::{
    RelayClientStream, RelayWsClient, connect_ws_auto_tls, normalize_relay_http_base,
    normalize_relay_ws_base,
};
pub use remote_hub::{
    DeviceRole, HostDirListing, MAX_PENDING_PAIRINGS, PairChallengeStatus, PairChallengeView,
    PairPollOutcome, PairedDeviceView, REMOTE_PAIRING_TTL_MS, RelayConnectionStatus,
    RelayHandshakeMsg, RelayHostConfig, RelayHostHandle, RemoteAgentOption,
    RemoteApprovalDecision, RemoteBlackboardEntry, RemoteBridgeEvent, RemoteBrowseDirEntry,
    RemoteContextChip, RemoteCreateThreadRequest, RemoteDeviceAdminAction, RemoteDiffFile,
    RemoteDiffHunk, RemoteDiffLine, RemoteEnvCheckItem, RemoteGitAction, RemoteGitCommitSummary,
    RemoteHostCatalog, RemoteHubConfig, RemoteHubServer, RemoteHubSessionView, RemoteHubState,
    RemoteMilestoneItem, RemoteModelOption, RemoteModuleSummary, RemoteMuxClientMsg,
    RemoteMuxServerMsg, RemotePairingStore, RemotePendingApprovalSummary, RemotePlanStep,
    RemoteProjectSummary, RemoteProviderSummary, RemoteQuestionOption, RemoteQueueAction,
    RemoteQueuedMessage, RemoteRoomMemberRuntime, RemoteScenarioOption, RemoteScheduleAction, RemoteScheduleItem,
    RemoteScheduleRunItem, RemoteSearchKind, RemoteSessionEventNode, RemoteSettingsOverview,
    RemoteSkillSummary, RemoteTaskAction, RemoteTaskItem, RemoteThreadFileContent,
    RemoteThreadFileEntry, RemoteThreadGitStatus, RemoteThreadMetaUpdate, RemoteThreadSnapshot,
    RemoteThreadSummary, RemoteTimelineItem, RemoteUpsertScheduleRequest, RemoteWorkLogEntry,
    RemoteWorkspaceBridge, RemoteWorkspaceEntry, RemoteWorkspaceEntryKind, WS_TICKET_TTL_MS,
    default_host_catalog, encode_redacted_mux_msg, fs_browse, fs_thread,
    spawn_relay_host_connector, static_web,
};
pub use remote_ipc::{
    RawIpcListener, RawIpcStream, RemoteServerPaths, cleanup_old_server_versions, connect_raw_ipc,
    ipc_client_authenticate, ipc_server_authenticate, read_local_auth_token,
    spawn_detached_server, write_local_auth_token,
};
pub use remote_protocol::{
    MuxChannelKind, MuxOpenMetadata, PtyFrame, PtyOpenRequest, REMOTE_PROTOCOL_VERSION,
    RemoteArch, RemoteBlackboardOp, RemoteControlRequest, RemoteControlResponse,
    RemoteDesktopSessionInfo, RemoteDesktopSessionSpec, RemoteDirEntry, RemoteGitFileEntry,
    RemoteGitStatus, RemoteOsKind, RemotePath, RemoteServerAsset, RemoteServerInfo,
    RemoteServerManifest, RemoteSessionFileKind, RemoteSessionSummary, RemoteTargetTriple,
    sha256_hex, verify_sha256_hex,
};
pub use server::{DaemonHostConfig, DaemonSessionHost, LivePush, serve_connection, serve_frame_session};
pub use ssh_bootstrap::{
    RemoteHostClient, RemoteInstallStrategy, RemoteProbeResult, ResolvedLocalArtifact,
    SshBootstrapConfig, SshHostSpec, build_proxy_launch_command, build_stdin_install_command,
    encode_powershell_command, install_remote_server_via_stdin, parse_probe_output,
    probe_remote_host, remote_server_cache_dir, resolve_local_remote_server_artifact,
    unix_probe_script, windows_probe_script,
};
pub use ssh_tunnel::{
    SshTarget, SshTunnelConfig, SshTunnelProcess, build_ssh_args, posix_shell_quote,
    serve_process_stdio, serve_stdio,
};
pub use webhook::{WebhookConfig, WebhookDispatcher, WebhookPayload};
pub use ws_transport::{
    MIN_REMOTE_TOKEN_LEN, MIN_REMOTE_TOKEN_UNIQUE_CHARS, WsServerConfig, WsServerListener,
    connect_ws, validate_ws_bind_security,
};

/// Options configuring which transports [`run_daemon`] / [`start_daemon`] expose.
#[derive(Clone, Default)]
pub struct DaemonRunOptions {
    pub ipc_endpoint: Option<IpcEndpoint>,
    pub ws_config: Option<WsServerConfig>,
    pub stdio: bool,
    pub host_config: DaemonHostConfig,
}

impl DaemonRunOptions {
    /// Configures a local OS-native IPC daemon (Unix socket `0600` or Windows named pipe).
    pub fn for_ipc(endpoint: IpcEndpoint) -> Self {
        Self {
            ipc_endpoint: Some(endpoint),
            ..Self::default()
        }
    }

    /// Configures an authenticated WebSocket daemon listener.
    pub fn for_ws(ws_config: WsServerConfig) -> Self {
        Self {
            ws_config: Some(ws_config),
            ..Self::default()
        }
    }

    /// Configures a single-stream stdio daemon (`qioqio-harness daemon --stdio`).
    pub fn for_stdio() -> Self {
        Self {
            stdio: true,
            ..Self::default()
        }
    }
}

/// Summary returned when [`run_daemon`] finishes cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonRunSummary {
    pub session_id: qioqio_core::SessionId,
    pub head_seq: u64,
    pub ws_local_addr: Option<SocketAddr>,
    pub ipc_endpoint: Option<IpcEndpoint>,
}

/// Handle to an already-bound running daemon, exposing actual bound ports before awaiting exit.
pub struct RunningDaemon {
    pub host: Arc<DaemonSessionHost>,
    pub ws_local_addr: Option<SocketAddr>,
    pub ipc_endpoint: Option<IpcEndpoint>,
    tasks: Vec<JoinHandle<DaemonResult<()>>>,
}

impl RunningDaemon {
    /// Signals all daemon listeners and sessions to shut down gracefully.
    pub fn shutdown(&self) {
        self.host.trigger_shutdown();
    }

    /// Waits for all active transport tasks to terminate and returns [`DaemonRunSummary`].
    pub async fn wait(self) -> DaemonResult<DaemonRunSummary> {
        let mut first_err: Option<DaemonError> = None;
        for handle in self.tasks {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
                Err(join_err) => {
                    if first_err.is_none() {
                        first_err = Some(DaemonError::Backend(format!(
                            "daemon task panicked: {join_err}"
                        )));
                    }
                }
            }
        }
        if let Some(err) = first_err {
            return Err(err);
        }
        Ok(DaemonRunSummary {
            session_id: self.host.session_id(),
            head_seq: self.host.current_head_seq().await,
            ws_local_addr: self.ws_local_addr,
            ipc_endpoint: self.ipc_endpoint,
        })
    }
}

/// Target transport descriptor for [`attach_session`].
#[derive(Clone, Debug)]
pub enum AttachTarget {
    Ipc(IpcEndpoint),
    WebSocket {
        url: String,
    },
    Ssh {
        uri: String,
        tunnel_config: SshTunnelConfig,
    },
}

/// Options passed to [`attach_session`] during the `ClientFrame::Hello` handshake.
#[derive(Clone, Debug)]
pub struct AttachOptions {
    pub auth_token: Option<String>,
    pub subscribe_from_seq: u64,
    pub client_os: String,
}

impl Default for AttachOptions {
    fn default() -> Self {
        Self {
            auth_token: None,
            subscribe_from_seq: 0,
            client_os: std::env::consts::OS.to_owned(),
        }
    }
}

/// Starts the daemon host and binds all configured listeners, returning immediately once bound.
pub async fn start_daemon(
    backend: Arc<dyn DaemonSessionBackend>,
    notifications: mpsc::UnboundedReceiver<BackendNotification>,
    options: DaemonRunOptions,
) -> DaemonResult<RunningDaemon> {
    if options.ipc_endpoint.is_none() && options.ws_config.is_none() && !options.stdio {
        return Err(DaemonError::InvalidTarget(
            "at least one daemon transport (ipc_endpoint, ws_config, or stdio) must be enabled"
                .to_owned(),
        ));
    }

    let host = DaemonSessionHost::start(backend, notifications, options.host_config);
    let mut tasks = Vec::new();
    let mut ipc_endpoint = None;
    let mut ws_local_addr = None;

    if let Some(ep) = options.ipc_endpoint {
        let listener = IpcListener::bind(&ep).await?;
        ipc_endpoint = Some(ep);
        let ipc_host = Arc::clone(&host);
        tasks.push(tokio::spawn(async move { listener.serve(ipc_host).await }));
    }

    if let Some(ws_cfg) = options.ws_config {
        let listener = WsServerListener::bind(ws_cfg).await?;
        ws_local_addr = Some(listener.local_addr());
        let ws_host = Arc::clone(&host);
        tasks.push(tokio::spawn(async move { listener.serve(ws_host).await }));
    }

    if options.stdio {
        let stdio_host = Arc::clone(&host);
        tasks.push(tokio::spawn(async move {
            let res = serve_process_stdio(Arc::clone(&stdio_host)).await;
            stdio_host.trigger_shutdown();
            res
        }));
    }

    Ok(RunningDaemon {
        host,
        ws_local_addr,
        ipc_endpoint,
        tasks,
    })
}

/// Core CLI entrypoint #1: starts a `qioqio-harness daemon` host and blocks until shutdown.
pub async fn run_daemon(
    backend: Arc<dyn DaemonSessionBackend>,
    notifications: mpsc::UnboundedReceiver<BackendNotification>,
    options: DaemonRunOptions,
) -> DaemonResult<DaemonRunSummary> {
    start_daemon(backend, notifications, options)
        .await?
        .wait()
        .await
}

/// Core CLI entrypoint #2: attaches to a local IPC, `ssh://` stdio tunnel, or `ws://`/`wss://`
/// daemon and completes the `Hello`/`Welcome` handshake.
pub async fn attach_session(
    target: AttachTarget,
    options: AttachOptions,
) -> DaemonResult<AttachedSession> {
    let mut client = match target {
        AttachTarget::Ipc(endpoint) => {
            let stream = connect_ipc(&endpoint).await?;
            let (rd, wr) = tokio::io::split(stream);
            DaemonClient::from_stream(rd, wr)
        }
        AttachTarget::WebSocket { url } => {
            let ws = connect_ws(&url, options.auth_token.as_deref()).await?;
            DaemonClient::from_websocket(ws)
        }
        AttachTarget::Ssh { uri, tunnel_config } => {
            let parsed = SshTarget::parse(&uri)?;
            let proc = SshTunnelProcess::spawn(&parsed, &tunnel_config)?;
            DaemonClient::from_stream_with_child(proc.stdout, proc.stdin, Some(proc.child))
        }
    };

    let welcome = client
        .handshake(
            options.auth_token,
            options.client_os,
            options.subscribe_from_seq,
        )
        .await?;
    Ok(AttachedSession::from_parts(
        welcome,
        options.subscribe_from_seq,
        client,
    ))
}

/// Core CLI entrypoint #3: gracefully detaches an attached client (`/detach`) while keeping the
/// daemon session alive in the background.
pub async fn detach_session(session: &mut AttachedSession) -> DaemonResult<DetachReceipt> {
    session.detach().await
}
