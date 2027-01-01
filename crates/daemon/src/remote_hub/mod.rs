//! Unified Multi-Session HTTP + Browser WebSocket Remote Hub for Mobile & Browser clients.
//!
//! Serves on a single TCP port (loopback only; use an authenticated encrypted tunnel or reverse proxy for remote clients):
//! - Runtime `--web-dist` / `$QIOQIO_WEB_DIST` SPA or embedded fallback Web/PWA companion UI
//! - QR/code device pairing (`POST /api/remote/pair/claim`, `GET /api/remote/pair/poll`)
//! - Browser-safe short-lived WS ticket exchange (`POST /api/remote/ws-ticket` with `Origin` check)
//! - Unified Desktop + CLI session discovery (`GET /api/remote/sessions`)
//! - Authenticated, Origin-validated, RBAC-enforced session WebSocket (`GET /api/remote/sessions/{id}/ws?ticket=...`)
//! - Instant Kill Switch disconnecting all active remote WS connections on `revoke_all_devices()`.

pub mod bridge;
pub mod bridge_dock;
pub mod bridge_ext;
pub mod bridge_settings;
pub mod fs_browse;
pub mod fs_thread;
pub mod http_routes;
pub mod mux_dispatch;
pub mod mux_dispatch_dock;
pub mod mux_dispatch_settings;
pub mod mux_dispatch_terminal;
pub mod mux_messages;
pub mod pairing;
pub mod relay_host;
pub mod static_web;
pub mod webrtc_peer;
pub mod ws_bridge;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qioqio_core::SessionId;
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::error::{DaemonError, DaemonResult};
use crate::ipc::IpcEndpoint;
use crate::multi_session::{HostedSessionsSnapshot, MultiSessionManager};
use crate::protocol::{DefaultSecretRedactor, OutboundRedactor};
use crate::server::DaemonSessionHost;

pub use bridge::{
    HostDirListing, RemoteAgentOption, RemoteApprovalDecision, RemoteBlackboardEntry,
    RemoteBridgeEvent, RemoteBrowseDirEntry, RemoteContextChip, RemoteCreateThreadRequest,
    RemoteDeviceAdminAction, RemoteDiffFile, RemoteDiffHunk, RemoteDiffLine, RemoteEnvCheckItem,
    RemoteGitAction, RemoteGitCommitSummary, RemoteHostCatalog, RemoteMilestoneItem,
    RemoteModelOption, RemoteModuleSummary, RemoteMuxClientMsg, RemoteMuxServerMsg,
    RemotePendingApprovalSummary, RemotePlanStep, RemoteProjectSummary, RemoteProviderSummary,
    RemoteQuestionOption, RemoteQueueAction, RemoteQueuedMessage, RemoteRoomMemberRuntime,
    RemoteScenarioOption,
    RemoteScheduleAction, RemoteScheduleItem, RemoteScheduleRunItem, RemoteSearchKind,
    RemoteSessionEventNode, RemoteSettingsOverview, RemoteSkillSummary, RemoteTaskAction,
    RemoteTaskItem, RemoteThreadFileContent, RemoteThreadFileEntry, RemoteThreadGitStatus,
    RemoteThreadMetaUpdate, RemoteThreadSnapshot, RemoteThreadSummary, RemoteTimelineItem,
    RemoteUpsertScheduleRequest, RemoteWorkLogEntry, RemoteWorkspaceBridge, RemoteWorkspaceEntry,
    RemoteWorkspaceEntryKind, default_host_catalog, encode_redacted_mux_msg,
};
pub use pairing::{
    DeviceRole, MAX_PENDING_PAIRINGS, PairChallengeStatus, PairChallengeView, PairPollOutcome,
    PairedDeviceView, REMOTE_PAIRING_TTL_MS, RemotePairingStore, WS_TICKET_TTL_MS,
};
pub use relay_host::{
    RelayConnectionStatus, RelayHandshakeMsg, RelayHostConfig, RelayHostHandle,
    spawn_relay_host_connector,
};

/// Configuration for [`RemoteHubServer`].
#[derive(Clone, Debug)]
pub struct RemoteHubConfig {
    pub bind_addr: SocketAddr,
    /// Optional explicit Origin allowlist for browser WebSocket upgrades and ticket exchanges.
    /// When empty, same-origin (`http://<Host>` / `https://<Host>`) and localhost origins are allowed.
    pub allowed_origins: HashSet<String>,
    /// Optional path to `qioqiod-sessions.json` so standalone CLI `chat --expose` sessions
    /// also appear in `GET /api/remote/sessions` and can be bridged over WebSocket.
    pub session_registry_path: Option<PathBuf>,
    pub serve_pwa: bool,
    /// Optional runtime static SPA bundle directory (`--web-dist` / `$QIOQIO_WEB_DIST`).
    pub web_dist_dir: Option<PathBuf>,
}

impl RemoteHubConfig {
    #[must_use]
    pub fn loopback(port: u16) -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], port)),
            allowed_origins: HashSet::new(),
            session_registry_path: None,
            serve_pwa: true,
            web_dist_dir: None,
        }
    }
}

/// Unified session summary returned by `GET /api/remote/sessions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHubSessionView {
    pub session_id: String,
    pub source: String,
    pub status: qioqio_core::SessionStatus,
    pub head_seq: u64,
    pub attached_clients: usize,
    pub pending_hitl_count: usize,
}

/// Shared state backing [`RemoteHubServer`], accessible from Desktop UI, CLI, and `qioqiod`.
pub struct RemoteHubState {
    pub sessions: Arc<MultiSessionManager>,
    pub pairing: Arc<RemotePairingStore>,
    pub redactor: Arc<dyn OutboundRedactor>,
    pub config: RemoteHubConfig,
    resolved_web_dist: Option<PathBuf>,
    workspace_bridge: Option<Arc<dyn RemoteWorkspaceBridge>>,
    revoke_tx: watch::Sender<u64>,
    shutdown_tx: watch::Sender<bool>,
}

impl RemoteHubState {
    #[must_use]
    pub fn new(
        sessions: Arc<MultiSessionManager>,
        config: RemoteHubConfig,
        redactor: Option<Arc<dyn OutboundRedactor>>,
    ) -> Arc<Self> {
        Self::with_components(
            sessions,
            Arc::new(RemotePairingStore::new()),
            config,
            redactor,
            None,
        )
    }

    /// Creates a [`RemoteHubState`] with a custom (e.g., persisted) pairing store and an optional
    /// Desktop [`RemoteWorkspaceBridge`] for live thread streaming and approvals.
    #[must_use]
    pub fn with_components(
        sessions: Arc<MultiSessionManager>,
        pairing: Arc<RemotePairingStore>,
        config: RemoteHubConfig,
        redactor: Option<Arc<dyn OutboundRedactor>>,
        workspace_bridge: Option<Arc<dyn RemoteWorkspaceBridge>>,
    ) -> Arc<Self> {
        let (revoke_tx, _) = watch::channel(0u64);
        let (shutdown_tx, _) = watch::channel(false);
        let resolved_web_dist = static_web::resolve_web_dist_dir(config.web_dist_dir.as_deref());
        Arc::new(Self {
            sessions,
            pairing,
            redactor: redactor.unwrap_or_else(|| Arc::new(DefaultSecretRedactor::new())),
            config,
            resolved_web_dist,
            workspace_bridge,
            revoke_tx,
            shutdown_tx,
        })
    }

    #[must_use]
    pub fn workspace_bridge(&self) -> Option<&Arc<dyn RemoteWorkspaceBridge>> {
        self.workspace_bridge.as_ref()
    }

    #[must_use]
    pub(super) fn resolved_web_dist(&self) -> Option<&Path> {
        self.resolved_web_dist.as_deref()
    }

    #[must_use]
    pub fn subscribe_revoke(&self) -> watch::Receiver<u64> {
        self.revoke_tx.subscribe()
    }

    #[must_use]
    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Emergency Kill Switch: revokes every paired device and immediately disconnects all active
    /// remote WebSocket connections.
    pub fn trigger_kill_switch(&self) -> usize {
        let count = self.pairing.revoke_all_devices();
        let next = self.revoke_tx.borrow().saturating_add(1);
        let _ = self.revoke_tx.send(next);
        count
    }

    /// Revokes one device and signals active sockets to re-check authorization.
    pub fn revoke_device(&self, device_id: &str) -> bool {
        let ok = self.pairing.revoke_device(device_id);
        if ok {
            let next = self.revoke_tx.borrow().saturating_add(1);
            let _ = self.revoke_tx.send(next);
        }
        ok
    }

    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Lists all active in-process `MultiSessionManager` sessions plus external CLI/daemon
    /// sessions published in `qioqiod-sessions.json`.
    pub async fn list_all_sessions(&self) -> Vec<RemoteHubSessionView> {
        let mut by_id: std::collections::BTreeMap<String, RemoteHubSessionView> =
            std::collections::BTreeMap::new();

        for s in self.sessions.list_sessions().await {
            let sid = s.session_id.as_str().to_owned();
            by_id.insert(
                sid.clone(),
                RemoteHubSessionView {
                    session_id: sid,
                    source: "hosted".to_owned(),
                    status: s.status,
                    head_seq: s.head_seq,
                    attached_clients: s.attached_clients,
                    pending_hitl_count: s.pending_hitl_count,
                },
            );
        }

        if let Some(ref reg_path) = self.config.session_registry_path
            && let Ok(snap) = HostedSessionsSnapshot::read_from_path(reg_path)
        {
            for rec in snap.sessions {
                by_id
                    .entry(rec.session_id.clone())
                    .or_insert(RemoteHubSessionView {
                        session_id: rec.session_id,
                        source: "cli_ipc".to_owned(),
                        status: rec.status,
                        head_seq: rec.head_seq,
                        attached_clients: rec.attached_clients,
                        pending_hitl_count: rec.pending_hitl_count,
                    });
            }
        }

        by_id.into_values().collect()
    }

    pub(super) async fn resolve_session_target(&self, session_id: &str) -> Option<HubSessionTarget> {
        let sid = SessionId::from_string(session_id);
        if let Some(host) = self.sessions.get(&sid).await {
            return Some(HubSessionTarget::InProcess(host));
        }
        if let Some(ref reg_path) = self.config.session_registry_path
            && let Ok(snap) = HostedSessionsSnapshot::read_from_path(reg_path)
            && let Some(rec) = snap.sessions.into_iter().find(|r| r.session_id == session_id)
            && let Some(ipc_target) = rec.ipc_target
        {
            return Some(HubSessionTarget::ExternalIpc(IpcEndpoint::from_target_string(
                &ipc_target,
            )));
        }
        None
    }

    pub(super) fn is_origin_allowed(&self, origin: Option<&str>, host_header: Option<&str>) -> bool {
        let Some(orig) = origin.map(str::trim).filter(|s| !s.is_empty()) else {
            // Non-browser native clients omit Origin.
            return true;
        };
        if !self.config.allowed_origins.is_empty() {
            return self.config.allowed_origins.contains(orig);
        }
        if let Some(host) = host_header.map(str::trim).filter(|s| !s.is_empty())
            && (orig == format!("http://{host}") || orig == format!("https://{host}"))
        {
            return true;
        }
        orig.starts_with("http://127.0.0.1:")
            || orig.starts_with("http://localhost:")
            || orig.starts_with("https://127.0.0.1:")
            || orig.starts_with("https://localhost:")
    }
}

pub(super) enum HubSessionTarget {
    InProcess(Arc<DaemonSessionHost>),
    ExternalIpc(IpcEndpoint),
}

/// Bound unified HTTP + Browser WebSocket Remote Hub listener.
pub struct RemoteHubServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    state: Arc<RemoteHubState>,
}

fn require_loopback_bind(addr: SocketAddr) -> DaemonResult<()> {
    if !addr.ip().is_loopback() {
        return Err(DaemonError::InsecureConfig(
            "Remote Hub itself is plaintext and accepts loopback bindings only; use an authenticated TLS proxy or encrypted tunnel for remote access".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn plaintext_hub_requires_loopback_before_binding() {
    for addr in ["127.0.0.1:0", "[::1]:0"] {
        assert!(require_loopback_bind(addr.parse().unwrap()).is_ok());
    }
    for addr in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
        assert!(matches!(
            require_loopback_bind(addr.parse().unwrap()),
            Err(DaemonError::InsecureConfig(_))
        ));
    }
}

impl RemoteHubServer {
    pub async fn bind(state: Arc<RemoteHubState>) -> DaemonResult<Self> {
        require_loopback_bind(state.config.bind_addr)?;
        let listener = TcpListener::bind(state.config.bind_addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            local_addr,
            state,
        })
    }

    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[must_use]
    pub fn state(&self) -> &Arc<RemoteHubState> {
        &self.state
    }

    pub async fn serve(self) -> DaemonResult<()> {
        let mut shutdown_rx = self.state.shutdown_tx.subscribe();
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                accepted = self.listener.accept() => {
                    let (stream, peer_addr) = accepted?;
                    let st = Arc::clone(&self.state);
                    tokio::spawn(async move {
                        if let Err(err) = handle_connection(st, stream).await {
                            tracing::debug!(peer = %peer_addr, error = %err, "remote hub connection closed");
                        }
                    });
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

async fn handle_connection(state: Arc<RemoteHubState>, stream: TcpStream) -> DaemonResult<()> {
    let mut peek_buf = vec![0u8; 8192];
    let n = stream.peek(&mut peek_buf).await?;
    if n == 0 {
        return Ok(());
    }
    let header_preview = String::from_utf8_lossy(&peek_buf[..n]);
    let first_line = header_preview.lines().next().unwrap_or("");
    let is_ws_upgrade = header_preview.lines().any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("upgrade:") && lower.contains("websocket")
    });

    if is_ws_upgrade {
        return ws_bridge::handle_browser_ws(state, stream, first_line).await;
    }
    http_routes::handle_http_request(state, stream).await
}
