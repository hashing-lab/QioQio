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
    IpcEndpoint, MultiSessionManager, MuxStream, RemoteDesktopSessionSpec, RemotePath,
    RemoteSessionSummary, connect_raw_ipc, serve_connection,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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

    /// Shuts down all in-process and external worker sessions tracked by this registry.
    pub async fn shutdown_all_sessions(&self) {
        let drained: Vec<(String, HostedEntry)> = self.entries.write().await.drain().collect();
        for (_, entry) in drained {
            if let HostedEntry::ExternalWorker(mut worker) = entry {
                let _ = tokio::time::timeout(Duration::from_secs(2), worker._child.kill()).await;
                let _ = tokio::time::timeout(Duration::from_secs(2), worker._child.wait()).await;
                #[cfg(unix)]
                {
                    let IpcEndpoint::UnixSocket(ref path) = worker.ipc_endpoint;
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), self.in_process.shutdown_all()).await;
    }

    /// Returns the number of currently tracked sessions.
    pub async fn active_count(&self) -> usize {
        self.entries.read().await.len()
    }

    /// Removes external workers that have already exited and unlinks their stale Unix sockets.
    pub async fn prune_dead_external_workers(&self) {
        let mut guard = self.entries.write().await;
        guard.retain(|_, entry| {
            let HostedEntry::ExternalWorker(worker) = entry else {
                return true;
            };
            match worker._child.try_wait() {
                Ok(None) => true,
                Ok(Some(_)) | Err(_) => {
                    #[cfg(unix)]
                    {
                        let IpcEndpoint::UnixSocket(ref path) = worker.ipc_endpoint;
                        let _ = std::fs::remove_file(path);
                    }
                    false
                }
            }
        });
    }

    /// Lists all active sessions hosted by this remote server.
    pub async fn list_sessions(&self) -> Vec<RemoteSessionSummary> {
        self.prune_dead_external_workers().await;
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
        self.open_or_spawn_session_with_tunnel(workdir, profile, requested_id, None)
            .await
    }

    /// Opens an existing session or spawns a `qioqio-harness daemon` worker with optional
    /// reverse `LlmTunnel` loopback URL injected into the worker environment.
    pub async fn open_or_spawn_session_with_tunnel(
        &self,
        workdir: RemotePath,
        profile: Option<String>,
        requested_id: Option<String>,
        llm_tunnel_url: Option<&str>,
    ) -> DaemonResult<RemoteSessionSummary> {
        self.prune_dead_external_workers().await;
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
        if !sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(DaemonError::InvalidTarget(format!(
                "invalid session_id '{sid}': only ASCII alphanumeric, '-', and '_' are allowed"
            )));
        }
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
        if let Some(tunnel_url) = llm_tunnel_url {
            cmd.env("QIOQIO_GATEWAY_BASE_URL", tunnel_url)
                .env("QIOQIO_GATEWAY_CONTROL_URL", tunnel_url);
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
        self.attach_stream_with_tunnel(stream, None).await
    }

    /// Attaches a `MuxChannelKind::Session` stream, forwarding an optional reverse `LlmTunnel`
    /// URL to any newly spawned `qioqio-harness daemon` worker.
    pub async fn attach_stream_with_tunnel(
        &self,
        stream: MuxStream,
        llm_tunnel_url: Option<String>,
    ) -> DaemonResult<()> {
        let meta = stream.metadata().clone();
        let target_id = if let Some(sid) = meta.session_id {
            sid
        } else if let Some(wd) = meta.workdir {
            self.open_or_spawn_session_with_tunnel(
                wd,
                meta.profile,
                None,
                llm_tunnel_url.as_deref(),
            )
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

    /// Spawns a remote `qioqio-harness chat --ui desktop-stdio` session directly on the remote
    /// host and bridges its NDJSON stdin/stdout streams over `stream`, rewriting any client-local
    /// loopback Gateway URLs to the active reverse `RemoteLlmTunnelBridge`.
    pub async fn serve_desktop_stdio_stream(
        &self,
        stream: MuxStream,
        spec: RemoteDesktopSessionSpec,
        llm_tunnel_url: Option<String>,
    ) -> DaemonResult<()> {
        let io = stream.into_async_io();
        let (mut mux_rd, mut mux_wr) = tokio::io::split(io);

        let resolved_dir = expand_remote_path(&spec.workdir);
        if !resolved_dir.is_dir() {
            let msg = format!(
                "remote session workdir '{}' does not exist",
                resolved_dir.display()
            );
            let _ = write_stream_error_line(&mut mux_wr, &msg).await;
            return Err(DaemonError::InvalidTarget(msg));
        }
        let Some(harness_bin) = find_harness_binary() else {
            let msg = "qioqio-harness binary not found on remote host (set QIOQIO_HARNESS_BIN or place it alongside qioqio-remote-server)".to_owned();
            let _ = write_stream_error_line(&mut mux_wr, &msg).await;
            return Err(DaemonError::Backend(msg));
        };

        let session_dir = resolve_remote_desktop_session_dir(&spec.thread_id);
        if let Err(err) = std::fs::create_dir_all(&session_dir) {
            let msg = format!(
                "failed creating remote session dir '{}': {err}",
                session_dir.display()
            );
            let _ = write_stream_error_line(&mut mux_wr, &msg).await;
            return Err(DaemonError::Io(err));
        }

        let _ = std::fs::create_dir_all(&self.run_dir);
        let mut temp_overlays: Vec<PathBuf> = Vec::new();
        for (idx, content) in spec.profile_overlay_tomls.iter().enumerate() {
            if content.trim().is_empty() {
                continue;
            }
            let path = self.run_dir.join(format!(
                "overlay-{}-{idx}.toml",
                Uuid::new_v4().simple()
            ));
            if std::fs::write(&path, content).is_ok() {
                temp_overlays.push(path);
            }
        }
        struct OverlayCleanup(Vec<PathBuf>);
        impl Drop for OverlayCleanup {
            fn drop(&mut self) {
                for p in &self.0 {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        let _overlay_guard = OverlayCleanup(temp_overlays.clone());

        let mut cmd = Command::new(&harness_bin);
        cmd.arg("chat")
            .args(["--ui", "desktop-stdio", "--workdir"])
            .arg(&resolved_dir)
            .arg("--session-dir")
            .arg(&session_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(prof) = spec.profile.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg("--profile").arg(prof);
        }
        for overlay in &temp_overlays {
            cmd.arg("--profile-overlay").arg(overlay);
        }
        for (flag, value) in [
            ("--provider", spec.provider.as_deref()),
            ("--model", spec.model_id.as_deref()),
            ("--effort", spec.effort.as_deref()),
            ("--executor", spec.executor.as_deref()),
        ] {
            if let Some(value) = value.map(str::trim).filter(|s| !s.is_empty()) {
                cmd.arg(flag).arg(value);
            }
        }
        if spec.adaptive_plugins {
            cmd.env("QIOQIO_ADAPTIVE_PLUGINS", "1");
        }
        for (key, val) in prepare_remote_desktop_env(
            &spec.extra_env,
            &session_dir,
            llm_tunnel_url.as_deref(),
        ) {
            cmd.env(key, val);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let msg = format!(
                    "failed spawning remote {}: {err}",
                    harness_bin.display()
                );
                let _ = write_stream_error_line(&mut mux_wr, &msg).await;
                return Err(DaemonError::Io(err));
            }
        };
        let mut child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| DaemonError::Backend("remote harness stdin unavailable".to_owned()))?;
        let mut child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| DaemonError::Backend("remote harness stdout unavailable".to_owned()))?;
        let child_stderr = child
            .stderr
            .take()
            .ok_or_else(|| DaemonError::Backend("remote harness stderr unavailable".to_owned()))?;

        let stderr_task = tokio::spawn(async move {
            let mut out = String::new();
            let mut lines = BufReader::new(child_stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if out.len() < 4096 {
                    out.extend(line.chars().take(4096 - out.len()));
                    out.push('\n');
                }
            }
            out
        });

        let in_task = tokio::spawn(async move {
            let _ = tokio::io::copy(&mut mux_rd, &mut child_stdin).await;
            let _ = child_stdin.shutdown().await;
        });

        let mut in_task = in_task;
        let client_closed_first = {
            let out_copy = async {
                let res = tokio::io::copy(&mut child_stdout, &mut mux_wr).await;
                let _ = mux_wr.flush().await;
                res
            };
            tokio::pin!(out_copy);

            let mut closed_first = false;
            tokio::select! {
                _ = &mut out_copy => {
                    in_task.abort();
                }
                _ = &mut in_task => {
                    closed_first = true;
                }
            }

            if closed_first {
                // Give the child a brief grace period to observe stdin EOF and finish cleanly,
                // then force-terminate so detached/cancelled remote turns never leak processes.
                let _ = tokio::time::timeout(Duration::from_secs(3), &mut out_copy).await;
                if child.try_wait().ok().flatten().is_none() {
                    let _ = child.kill().await;
                }
            }
            closed_first
        };

        let status = child.wait().await?;
        let stderr = stderr_task.await.unwrap_or_default();
        if !status.success() && !client_closed_first {
            let detail = stderr.trim();
            let msg = if detail.is_empty() {
                format!("remote qioqio-harness exited with {status}")
            } else {
                detail.to_owned()
            };
            let _ = write_stream_error_line(&mut mux_wr, &msg).await;
        }
        let _ = mux_wr.shutdown().await;
        Ok(())
    }
}

async fn write_stream_error_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    message: &str,
) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(&serde_json::json!({
        "type": "error",
        "message": message,
    }))
    .unwrap_or_default();
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}

pub(crate) fn resolve_remote_desktop_session_dir(thread_id: &str) -> PathBuf {
    let safe_id: String = thread_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let safe_id = if safe_id.is_empty() {
        "session".to_owned()
    } else {
        safe_id
    };
    let base = std::env::var("QIOQIO_HOME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .ok()
                .map(|h| PathBuf::from(h.trim()).join(".qioqio"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("qioqio"));
    base.join("desktop-remote").join("sessions").join(safe_id)
}

/// Rewrites client-local loopback Gateway URLs (`http://127.0.0.1:<port>...`, `localhost`, `[::1]`)
/// to point at the remote server's active `RemoteLlmTunnelBridge`, preserving URL path suffixes
/// such as `/v1`.
#[must_use]
pub fn rewrite_loopback_gateway_url(raw: &str, tunnel_base: &str) -> String {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return raw.to_owned();
    };
    let (authority, suffix) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let auth_lower = authority.to_ascii_lowercase();
    let is_loopback = auth_lower == "127.0.0.1"
        || auth_lower.starts_with("127.0.0.1:")
        || auth_lower == "localhost"
        || auth_lower.starts_with("localhost:")
        || auth_lower == "[::1]"
        || auth_lower.starts_with("[::1]:");
    if !is_loopback {
        return raw.to_owned();
    }
    format!("{}{}", tunnel_base.trim_end_matches('/'), suffix)
}

/// Filters and rewrites Desktop environment variables for remote `qioqio-harness` execution.
#[must_use]
pub fn prepare_remote_desktop_env(
    extra_env: &[(String, String)],
    remote_session_dir: &std::path::Path,
    llm_tunnel_url: Option<&str>,
) -> Vec<(String, String)> {
    const GATEWAY_URL_KEYS: &[&str] = &[
        "ANTHROPIC_BASE_URL",
        "OPENAI_BASE_URL",
        "QIOQIO_GATEWAY_BASE_URL",
        "QIOQIO_GATEWAY_CONTROL_URL",
        "QIOQIO_LLM_URL",
    ];
    let mut out = Vec::with_capacity(extra_env.len() + 2);
    let mut has_gw_base = false;
    let mut has_gw_ctrl = false;
    for (k, v) in extra_env {
        if k == "QIOQIO_SCHEDULE_SESSION_DIR" {
            out.push((k.clone(), remote_session_dir.display().to_string()));
            continue;
        }
        // Host-local asset root paths do not exist on the remote machine; let the remote
        // harness resolve its own `$QIOQIO_HOME/assets` directory.
        if matches!(
            k.as_str(),
            "QIOQIO_ASSETS_GLOBAL_DIR"
                | "QIOQIO_ASSETS_PROJECT_DIR"
                | "QIOQIO_ASSET_SESSION_DIR"
                | "QIOQIO_ASSET_SPACE_DIR"
                | "QIOQIO_ASSET_SPACE_PROJECT_ROOT"
                | "QIOQIO_FACTS_DIR"
        ) {
            continue;
        }
        if let Some(tunnel) = llm_tunnel_url
            && GATEWAY_URL_KEYS.contains(&k.as_str())
        {
            if k == "QIOQIO_GATEWAY_BASE_URL" {
                has_gw_base = true;
            }
            if k == "QIOQIO_GATEWAY_CONTROL_URL" {
                has_gw_ctrl = true;
            }
            out.push((k.clone(), rewrite_loopback_gateway_url(v, tunnel)));
            continue;
        }
        out.push((k.clone(), v.clone()));
    }
    if let Some(tunnel) = llm_tunnel_url {
        if !has_gw_base {
            out.push(("QIOQIO_GATEWAY_BASE_URL".to_owned(), tunnel.to_owned()));
        }
        if !has_gw_ctrl {
            out.push(("QIOQIO_GATEWAY_CONTROL_URL".to_owned(), tunnel.to_owned()));
        }
    }
    out
}

enum AttachRoute {
    InProcess(SessionId),
    External(IpcEndpoint),
}

pub(crate) fn find_harness_binary() -> Option<PathBuf> {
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

#[cfg(test)]
mod tests {
    use super::{prepare_remote_desktop_env, rewrite_loopback_gateway_url};
    use std::path::Path;

    #[test]
    fn rewrite_loopback_gateway_url_preserves_suffix_and_leaves_external_urls() {
        assert_eq!(
            rewrite_loopback_gateway_url("http://127.0.0.1:18492/v1", "http://127.0.0.1:41234"),
            "http://127.0.0.1:41234/v1"
        );
        assert_eq!(
            rewrite_loopback_gateway_url("http://localhost:8787", "http://127.0.0.1:41234"),
            "http://127.0.0.1:41234"
        );
        assert_eq!(
            rewrite_loopback_gateway_url("http://[::1]:9000/v1/messages", "http://127.0.0.1:41234"),
            "http://127.0.0.1:41234/v1/messages"
        );
        assert_eq!(
            rewrite_loopback_gateway_url("https://api.openai.com/v1", "http://127.0.0.1:41234"),
            "https://api.openai.com/v1"
        );
    }

    #[test]
    fn prepare_remote_desktop_env_rewrites_gateway_and_strips_host_paths() {
        let env = vec![
            ("OPENAI_BASE_URL".to_owned(), "http://127.0.0.1:19999/v1".to_owned()),
            ("ANTHROPIC_BASE_URL".to_owned(), "http://127.0.0.1:19999".to_owned()),
            ("QIOQIO_SCHEDULE_SESSION_DIR".to_owned(), "/home/host/.qioqio/s".to_owned()),
            ("QIOQIO_ASSET_SPACE_DIR".to_owned(), "/home/host/.qioqio/assets".to_owned()),
            ("QIOQIO_ASSETS_GLOBAL_DIR".to_owned(), "/home/host/.qioqio/assets".to_owned()),
            ("QIOQIO_ASSETS_PROJECT_DIR".to_owned(), "/home/host/.qioqio/projects/p1/assets".to_owned()),
            ("QIOQIO_ASSET_SESSION_DIR".to_owned(), "/home/host/.qioqio/sessions/s1/assets".to_owned()),
            ("QIOQIO_LANG".to_owned(), "zh-CN".to_owned()),
        ];
        let out = prepare_remote_desktop_env(
            &env,
            Path::new("/data/qioqio/desktop-remote/sessions/th-1"),
            Some("http://127.0.0.1:50505"),
        );
        let find = |k: &str| out.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(find("OPENAI_BASE_URL"), Some("http://127.0.0.1:50505/v1"));
        assert_eq!(find("ANTHROPIC_BASE_URL"), Some("http://127.0.0.1:50505"));
        assert_eq!(find("QIOQIO_GATEWAY_BASE_URL"), Some("http://127.0.0.1:50505"));
        assert_eq!(find("QIOQIO_GATEWAY_CONTROL_URL"), Some("http://127.0.0.1:50505"));
        assert_eq!(
            find("QIOQIO_SCHEDULE_SESSION_DIR"),
            Some("/data/qioqio/desktop-remote/sessions/th-1")
        );
        assert_eq!(find("QIOQIO_ASSET_SPACE_DIR"), None);
        assert_eq!(find("QIOQIO_ASSETS_GLOBAL_DIR"), None);
        assert_eq!(find("QIOQIO_ASSETS_PROJECT_DIR"), None);
        assert_eq!(find("QIOQIO_ASSET_SESSION_DIR"), None);
        assert_eq!(find("QIOQIO_LANG"), Some("zh-CN"));
    }
}
