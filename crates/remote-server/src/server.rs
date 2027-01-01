//! Persistent headless `qioqio-remote-server serve` daemon hosting multiplexed Control,
//! Workspace, PTY, and Harness Session channels over OS-native local IPC with token auth.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use qioqio_daemon::{
    DaemonResult, DefaultSecretRedactor, MuxChannelKind, MuxConnection, MuxRole, MuxStream,
    OutboundRedactor, RawIpcListener, RemoteControlRequest, RemoteControlResponse,
    RemoteHubConfig, RemoteHubServer, RemoteHubState, RemoteLlmTunnelBridge, RemoteServerPaths,
    cleanup_old_server_versions, ipc_server_authenticate, write_local_auth_token,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, watch};

use crate::collect_server_info;
use crate::pty::serve_pty_stream;
use crate::session_artifacts::{
    compact_session, desktop_session_info, fact_cloud_detail, fact_cloud_revise,
    fact_cloud_snapshot, mutate_blackboard, read_blackboard, read_session_file, rewind_session,
};
use crate::session_host::RemoteSessionRegistry;
use crate::workspace::{git_diff, git_status, list_dir, read_file_range};

/// Runtime configuration for [`run_server`] / [`start_server`].
#[derive(Clone, Debug)]
pub struct RemoteServerConfig {
    pub paths: RemoteServerPaths,
    /// Automatically exit when no clients, sessions, or PTYs remain for this duration (`None` = disabled).
    pub idle_timeout: Option<Duration>,
    /// Number of recent version directories retained under `server_root_dir`.
    pub max_retained_versions: usize,
    /// Optional opt-in Mobile/Browser Remote Hub HTTP+WSS listener address (default `None` / OFF).
    pub remote_hub_bind: Option<SocketAddr>,
    /// Enable per-connection reverse `LlmTunnel` loopback bridge (borrows client's local Gateway).
    pub enable_llm_tunnel: bool,
}

impl RemoteServerConfig {
    pub fn for_instance(instance_id: &str, idle_timeout_secs: u64) -> DaemonResult<Self> {
        Ok(Self {
            paths: RemoteServerPaths::resolve(instance_id)?,
            idle_timeout: (idle_timeout_secs > 0).then(|| Duration::from_secs(idle_timeout_secs)),
            max_retained_versions: 2,
            remote_hub_bind: None,
            enable_llm_tunnel: false,
        })
    }
}

/// Shared state inside a running persistent `qioqio-remote-server`.
pub struct RemoteServerState {
    pub instance_id: String,
    pub started_at: Instant,
    pub sessions: Arc<RemoteSessionRegistry>,
    pub redactor: Arc<dyn OutboundRedactor>,
    active_clients: AtomicUsize,
    active_ptys: AtomicUsize,
    activity_notify: Notify,
    shutdown_tx: watch::Sender<bool>,
}

impl RemoteServerState {
    #[must_use]
    pub fn new(
        instance_id: String,
        run_dir: std::path::PathBuf,
        redactor: Arc<dyn OutboundRedactor>,
    ) -> (Arc<Self>, watch::Receiver<bool>) {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let state = Arc::new(Self {
            instance_id,
            started_at: Instant::now(),
            sessions: Arc::new(RemoteSessionRegistry::new(run_dir)),
            redactor,
            active_clients: AtomicUsize::new(0),
            active_ptys: AtomicUsize::new(0),
            activity_notify: Notify::new(),
            shutdown_tx,
        });
        (state, shutdown_rx)
    }

    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    #[must_use]
    pub fn active_clients(&self) -> usize {
        self.active_clients.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn active_ptys(&self) -> usize {
        self.active_ptys.load(Ordering::Acquire)
    }

    /// Serves a single authenticated raw Mux v2 connection (either from `RawIpcListener` or
    /// direct in-memory transport in tests).
    pub async fn handle_mux_connection<R, W>(self: Arc<Self>, reader: R, writer: W)
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        self.handle_mux_connection_with_options(reader, writer, false)
            .await;
    }

    /// Serves a single authenticated raw Mux v2 connection with optional reverse `LlmTunnel`.
    pub async fn handle_mux_connection_with_options<R, W>(
        self: Arc<Self>,
        reader: R,
        writer: W,
        enable_llm_tunnel: bool,
    ) where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        self.active_clients.fetch_add(1, Ordering::AcqRel);
        self.activity_notify.notify_waiters();

        let (mux, mut incoming) = MuxConnection::start(MuxRole::Server, reader, writer);
        let llm_bridge = if enable_llm_tunnel {
            match RemoteLlmTunnelBridge::start(mux.clone()).await {
                Ok(bridge) => {
                    tracing::info!(
                        llm_tunnel = %bridge.base_url(),
                        "reverse LlmTunnel bridge active for remote connection"
                    );
                    Some(bridge)
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed starting reverse LlmTunnel bridge");
                    None
                }
            }
        } else {
            None
        };
        let llm_tunnel_url = llm_bridge.as_ref().map(RemoteLlmTunnelBridge::base_url);
        while let Some(stream) = incoming.accept().await {
            let st = Arc::clone(&self);
            let tunnel_url = llm_tunnel_url.clone();
            tokio::spawn(async move {
                st.dispatch_stream(stream, tunnel_url).await;
            });
        }
        drop(llm_bridge);
        mux.close();

        self.active_clients.fetch_sub(1, Ordering::AcqRel);
        self.activity_notify.notify_waiters();
    }

    async fn dispatch_stream(
        self: Arc<Self>,
        stream: MuxStream,
        llm_tunnel_url: Option<String>,
    ) {
        match stream.kind() {
            MuxChannelKind::Control | MuxChannelKind::Workspace => {
                self.serve_control_stream(stream, llm_tunnel_url.as_deref())
                    .await;
            }
            MuxChannelKind::Pty => {
                let Some(pty_req) = stream.metadata().pty.clone() else {
                    return;
                };
                self.active_ptys.fetch_add(1, Ordering::AcqRel);
                self.activity_notify.notify_waiters();
                serve_pty_stream(stream, pty_req).await;
                self.active_ptys.fetch_sub(1, Ordering::AcqRel);
                self.activity_notify.notify_waiters();
            }
            MuxChannelKind::Session => {
                if let Some(desktop_spec) = stream.metadata().desktop_session.clone() {
                    self.active_ptys.fetch_add(1, Ordering::AcqRel);
                    self.activity_notify.notify_waiters();
                    if let Err(err) = self
                        .sessions
                        .serve_desktop_stdio_stream(stream, desktop_spec, llm_tunnel_url)
                        .await
                    {
                        tracing::debug!(error = %err, "remote desktop-stdio stream closed with error");
                    }
                    self.active_ptys.fetch_sub(1, Ordering::AcqRel);
                    self.activity_notify.notify_waiters();
                } else if let Err(err) = self
                    .sessions
                    .attach_stream_with_tunnel(stream, llm_tunnel_url)
                    .await
                {
                    tracing::debug!(error = %err, "remote session stream closed with error");
                }
            }
            MuxChannelKind::LlmTunnel => {
                tracing::debug!("inbound LlmTunnel stream is client-terminated; ignoring on server");
            }
        }
    }

    async fn serve_control_stream(&self, stream: MuxStream, llm_tunnel_url: Option<&str>) {
        let io = stream.into_async_io();
        let (rd, mut wr) = tokio::io::split(io);
        let mut lines = BufReader::new(rd).lines();

        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (is_shutdown, resp) = match serde_json::from_str::<RemoteControlRequest>(trimmed) {
                Ok(req) => (
                    matches!(req, RemoteControlRequest::ShutdownServer),
                    self.execute_control_request(req, llm_tunnel_url).await,
                ),
                Err(err) => (
                    false,
                    RemoteControlResponse::Error {
                        code: "bad_request".to_owned(),
                        message: format!("invalid control request JSON: {err}"),
                    },
                ),
            };
            let redacted = resp
                .redact_with(self.redactor.as_ref())
                .unwrap_or_else(|e| RemoteControlResponse::Error {
                    code: "redaction_error".to_owned(),
                    message: e.to_string(),
                });
            let Ok(mut payload) = serde_json::to_vec(&redacted) else {
                break;
            };
            payload.push(b'\n');
            if wr.write_all(&payload).await.is_err() || wr.flush().await.is_err() {
                break;
            }
            if is_shutdown {
                // Trigger shutdown strictly AFTER flushing ShuttingDown so the client receives
                // the acknowledgement before `run_server` tears down the IPC socket.
                self.trigger_shutdown();
                break;
            }
        }
    }

    async fn execute_control_request(
        &self,
        req: RemoteControlRequest,
        llm_tunnel_url: Option<&str>,
    ) -> RemoteControlResponse {
        match req {
            RemoteControlRequest::HostInfo => RemoteControlResponse::HostInfo {
                info: collect_server_info(&self.instance_id, self.started_at.elapsed().as_secs()),
            },
            RemoteControlRequest::ListDir {
                path,
                include_hidden,
            } => match list_dir(path.as_ref(), include_hidden) {
                Ok((resolved_path, entries)) => RemoteControlResponse::ListDir {
                    resolved_path,
                    entries,
                },
                Err(err) => RemoteControlResponse::Error {
                    code: "list_dir_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::ReadFileRange {
                path,
                offset,
                max_bytes,
            } => match read_file_range(&path, offset, max_bytes, self.redactor.as_ref()) {
                Ok((resolved_path, content, truncated, total_bytes, is_binary)) => {
                    RemoteControlResponse::ReadFileRange {
                        resolved_path,
                        content,
                        truncated,
                        total_bytes,
                        is_binary,
                    }
                }
                Err(err) => RemoteControlResponse::Error {
                    code: "read_file_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::GitStatus { workdir } => match git_status(&workdir).await {
                Ok(status) => RemoteControlResponse::GitStatus { status },
                Err(err) => RemoteControlResponse::Error {
                    code: "git_status_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::GitDiff {
                workdir,
                path,
                staged,
                max_bytes,
            } => match git_diff(
                &workdir,
                path.as_deref(),
                staged,
                max_bytes,
                self.redactor.as_ref(),
            )
            .await
            {
                Ok((diff, truncated)) => RemoteControlResponse::GitDiff { diff, truncated },
                Err(err) => RemoteControlResponse::Error {
                    code: "git_diff_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::ListSessions => RemoteControlResponse::ListSessions {
                sessions: self.sessions.list_sessions().await,
            },
            RemoteControlRequest::OpenSession {
                workdir,
                profile,
                session_id,
            } => match self
                .sessions
                .open_or_spawn_session_with_tunnel(workdir, profile, session_id, llm_tunnel_url)
                .await
            {
                Ok(session) => RemoteControlResponse::OpenSession { session },
                Err(err) => RemoteControlResponse::Error {
                    code: "open_session_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::DesktopSessionInfo { thread_id, workdir } => {
                RemoteControlResponse::DesktopSessionInfo {
                    info: desktop_session_info(&thread_id, workdir.as_ref()),
                }
            }
            RemoteControlRequest::ReadBlackboard { thread_id, workdir } => {
                match read_blackboard(&thread_id, workdir.as_ref()) {
                    Ok(data) => RemoteControlResponse::BlackboardData {
                        store_path: data.store_path,
                        backend: data.backend,
                        entries: data.entries,
                        intents: data.intents,
                    },
                    Err(err) => RemoteControlResponse::Error {
                        code: "read_blackboard_failed".to_owned(),
                        message: err.to_string(),
                    },
                }
            }
            RemoteControlRequest::MutateBlackboard {
                thread_id,
                workdir,
                mutation,
            } => match mutate_blackboard(&thread_id, workdir.as_ref(), mutation) {
                Ok((store_path, version, removed)) => RemoteControlResponse::BlackboardMutated {
                    store_path,
                    version,
                    removed,
                },
                Err(err) => RemoteControlResponse::Error {
                    code: "mutate_blackboard_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::ReadSessionFile {
                thread_id,
                file,
                tail_bytes,
            } => match read_session_file(&thread_id, file, tail_bytes, self.redactor.as_ref()) {
                Ok((resolved_path, content, truncated, total_bytes)) => {
                    RemoteControlResponse::SessionFile {
                        resolved_path,
                        content,
                        truncated,
                        total_bytes,
                    }
                }
                Err(err) => RemoteControlResponse::Error {
                    code: "read_session_file_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::RewindSession {
                thread_id,
                event_id,
            } => match rewind_session(&thread_id, &event_id).await {
                Ok(event_id) => RemoteControlResponse::SessionRewound { event_id },
                Err(err) => RemoteControlResponse::Error {
                    code: "rewind_session_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::CompactSession {
                thread_id,
                workdir,
                target_tokens,
                request_id,
            } => match compact_session(
                &thread_id,
                &workdir,
                target_tokens,
                request_id.as_deref(),
                llm_tunnel_url,
            )
            .await
            {
                Ok(outcome_json) => RemoteControlResponse::SessionCompacted { outcome_json },
                Err(err) => RemoteControlResponse::Error {
                    code: "compact_session_failed".to_owned(),
                    message: err.to_string(),
                },
            },
            RemoteControlRequest::FactCloudSnapshot { limit } => {
                match fact_cloud_snapshot(limit) {
                    Ok((facts_dir, initialized, snapshot_json)) => {
                        RemoteControlResponse::FactCloudSnapshot {
                            facts_dir,
                            initialized,
                            snapshot_json,
                        }
                    }
                    Err(err) => RemoteControlResponse::Error {
                        code: "fact_cloud_snapshot_failed".to_owned(),
                        message: err.to_string(),
                    },
                }
            }
            RemoteControlRequest::FactCloudDetail { fact_id } => {
                match fact_cloud_detail(&fact_id) {
                    Ok(detail_json) => RemoteControlResponse::FactCloudDetail { detail_json },
                    Err(err) => RemoteControlResponse::Error {
                        code: "fact_cloud_detail_failed".to_owned(),
                        message: err.to_string(),
                    },
                }
            }
            RemoteControlRequest::FactCloudRevise { request_json } => {
                match fact_cloud_revise(&request_json) {
                    Ok((ok, message)) => RemoteControlResponse::FactCloudRevise { ok, message },
                    Err(err) => RemoteControlResponse::Error {
                        code: "fact_cloud_revise_failed".to_owned(),
                        message: err.to_string(),
                    },
                }
            }
            RemoteControlRequest::Ping { ts_ms } => RemoteControlResponse::Pong {
                ts_ms,
                server_pid: std::process::id(),
            },
            RemoteControlRequest::ShutdownServer => RemoteControlResponse::ShuttingDown,
        }
    }
}

/// Starts and serves the persistent remote server daemon until shutdown or idle timeout.
pub async fn run_server(config: RemoteServerConfig) -> DaemonResult<()> {
    let mut listener = RawIpcListener::bind(&config.paths.ipc_endpoint).await?;
    let auth_token = write_local_auth_token(&config.paths.token_file)?;
    let _ = std::fs::write(&config.paths.pid_file, format!("{}\n", std::process::id()));

    // Best-effort LRU cleanup of stale sibling version directories.
    let current_dir_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()));
    let _ = cleanup_old_server_versions(
        &config.paths.server_root_dir,
        current_dir_name.as_deref(),
        config.max_retained_versions.max(1),
    );

    let redactor: Arc<dyn OutboundRedactor> = Arc::new(DefaultSecretRedactor::new());
    let (state, mut shutdown_rx) = RemoteServerState::new(
        config.paths.instance_id.clone(),
        config.paths.run_dir.clone(),
        Arc::clone(&redactor),
    );

    let remote_hub_handle = if let Some(bind_addr) = config.remote_hub_bind {
        let mut hub_cfg = RemoteHubConfig::loopback(bind_addr.port());
        hub_cfg.bind_addr = bind_addr;
        let hub_state = RemoteHubState::new(
            state.sessions.multi_session_manager(),
            hub_cfg,
            Some(Arc::clone(&redactor)),
        );
        let hub_server = RemoteHubServer::bind(Arc::clone(&hub_state)).await?;
        let bound = hub_server.local_addr();
        tracing::info!(remote_hub = %bound, "mobile/browser Remote Hub listening on remote server");
        let task = tokio::spawn(async move {
            let _ = hub_server.serve().await;
        });
        Some((hub_state, task))
    } else {
        None
    };

    if let Some(idle_limit) = config.idle_timeout {
        let idle_state = Arc::clone(&state);
        let mut idle_shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                if *idle_shutdown.borrow() {
                    break;
                }
                let is_idle = idle_state.active_clients() == 0
                    && idle_state.active_ptys() == 0
                    && idle_state.sessions.active_count().await == 0;
                if !is_idle {
                    tokio::select! {
                        _ = idle_state.activity_notify.notified() => continue,
                        _ = idle_shutdown.changed() => break,
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(idle_limit) => {
                        let still_idle = idle_state.active_clients() == 0
                            && idle_state.active_ptys() == 0
                            && idle_state.sessions.active_count().await == 0;
                        if still_idle {
                            tracing::info!(
                                idle_secs = idle_limit.as_secs(),
                                "remote server idle timeout reached; shutting down cleanly"
                            );
                            idle_state.trigger_shutdown();
                            break;
                        }
                    }
                    _ = idle_state.activity_notify.notified() => {}
                    _ = idle_shutdown.changed() => break,
                }
            }
        });
    }

    tracing::info!(
        instance = %config.paths.instance_id,
        ipc = %config.paths.ipc_endpoint.to_target_string(),
        pid = std::process::id(),
        "qioqio-remote-server listening"
    );

    let enable_llm_tunnel = config.enable_llm_tunnel;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            accepted = listener.accept() => {
                let stream = accepted?;
                let expected = auth_token.clone();
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    match ipc_server_authenticate(stream, &expected).await {
                        Ok(authed_reader) => {
                            let (rd, wr) = tokio::io::split(authed_reader);
                            st.handle_mux_connection_with_options(rd, wr, enable_llm_tunnel).await;
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "rejected unauthenticated local IPC proxy client");
                        }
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

    if let Some((hub_state, task)) = remote_hub_handle {
        hub_state.trigger_shutdown();
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }
    state.sessions.shutdown_all_sessions().await;

    let _ = std::fs::remove_file(&config.paths.pid_file);
    let _ = std::fs::remove_file(&config.paths.token_file);
    Ok(())
}
