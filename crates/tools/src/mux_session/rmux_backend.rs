//! Host `rmux` backend. Prefers the daemon-backed `rmux-sdk` native async
//! client bound to a scope-private socket/pipe (sandbox isolation); when the
//! SDK cannot connect it degrades to driving the `rmux` CLI directly with
//! `RMUX_DISABLE_TMUX_FALLBACK=1` so it never silently re-enters tmux.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rmux_sdk::{
    EnsureSession, EnsureSessionPolicy, ProcessSpec, Rmux, RmuxEndpoint, SessionName,
    TerminalSizeSpec,
};
use tokio::sync::Mutex as AsyncMutex;

use crate::error::{ToolError, ToolsResult};

use super::MuxSendMode;
use super::chunked_io::{CHUNK_TARGET_BYTES, CHUNK_YIELD_MS, needs_bridge, stage_bridge_file, write_chunked};
use super::rmux_cli::RmuxCliRunner;
use super::{
    MAX_PANE_LINES, MuxBackendKind, MuxConfig, MuxSessionInfo, now_ms, owner_matches,
    validate_session_id,
};

#[derive(Clone, Debug)]
struct RmuxTrackedSession {
    info: MuxSessionInfo,
    owner_session: Option<String>,
}

enum RmuxTransport {
    Sdk(Arc<Rmux>),
    Cli,
}

pub(super) struct RmuxBackend {
    config: MuxConfig,
    endpoint: RmuxEndpoint,
    scope_root: PathBuf,
    sdk: AsyncMutex<Option<Arc<Rmux>>>,
    cli_mode: AtomicBool,
    cli: RmuxCliRunner,
    sessions: AsyncMutex<BTreeMap<String, RmuxTrackedSession>>,
}

impl RmuxBackend {
    pub(super) fn new(config: &MuxConfig, endpoint: RmuxEndpoint, scope_root: PathBuf) -> Self {
        let cli = RmuxCliRunner::new(
            config.rmux_binary.clone(),
            match &endpoint {
                RmuxEndpoint::UnixSocket(p) => Some(p.clone()),
                _ => None,
            },
            config.command_timeout_ms,
        );
        Self {
            config: config.clone(),
            endpoint,
            scope_root,
            sdk: AsyncMutex::new(None),
            cli_mode: AtomicBool::new(false),
            cli,
            sessions: AsyncMutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn endpoint(&self) -> &RmuxEndpoint {
        &self.endpoint
    }

    /// Connected SDK facade for native waits, or an error when the backend is
    /// currently on the CLI transport.
    pub(super) async fn sdk_facade(&self) -> ToolsResult<Arc<Rmux>> {
        match self.transport().await? {
            RmuxTransport::Sdk(facade) => Ok(facade),
            RmuxTransport::Cli => Err(ToolError::Sandbox(
                "rmux CLI transport has no SDK facade".to_owned(),
            )),
        }
    }

    async fn transport(&self) -> ToolsResult<RmuxTransport> {
        if self.cli_mode.load(Ordering::Relaxed) {
            return Ok(RmuxTransport::Cli);
        }
        let mut guard = self.sdk.lock().await;
        if let Some(facade) = guard.as_ref() {
            return Ok(RmuxTransport::Sdk(Arc::clone(facade)));
        }
        let mut builder = Rmux::builder().default_timeout(Duration::from_millis(
            self.config.command_timeout_ms.max(1_000),
        ));
        builder = match &self.endpoint {
            RmuxEndpoint::UnixSocket(path) => builder.unix_socket(path.clone()),
            RmuxEndpoint::WindowsPipe(pipe) => builder.windows_pipe(pipe.clone()),
            _ => builder.default_endpoint(),
        };
        match builder.connect_or_start().await {
            Ok(facade) => {
                let facade = Arc::new(facade);
                *guard = Some(Arc::clone(&facade));
                Ok(RmuxTransport::Sdk(facade))
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "rmux-sdk connect_or_start failed; degrading to the rmux CLI transport"
                );
                self.cli_mode.store(true, Ordering::Relaxed);
                Ok(RmuxTransport::Cli)
            }
        }
    }

    fn session_name(id: &str) -> ToolsResult<SessionName> {
        validate_session_id(id)?;
        SessionName::new(id.to_owned()).map_err(|err| ToolError::InvalidInput {
            tool: "mux_session".to_owned(),
            message: format!("rmux rejected session name '{id}': {err}"),
        })
    }

    pub(super) async fn new_session(
        &self,
        id: &str,
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        owner_session: Option<&str>,
    ) -> ToolsResult<MuxSessionInfo> {
        validate_session_id(id)?;
        {
            let sessions = self.sessions.lock().await;
            if sessions.contains_key(id) {
                return Err(ToolError::Conflict {
                    tool: "mux_session".to_owned(),
                    message: format!("session '{id}' already exists"),
                });
            }
        }
        let name = Self::session_name(id)?;
        let sanitized_env: BTreeMap<String, String> = env
            .iter()
            .filter(|(k, _)| !qioqio_sandbox::should_strip_secret_env_key(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        match self.transport().await? {
            RmuxTransport::Sdk(facade) => {
                let mut process =
                    ProcessSpec::shell(super::format_shell_with_env(command, &sanitized_env));
                if !sanitized_env.is_empty() {
                    process.environment =
                        Some(sanitized_env.iter().map(|(k, v)| format!("{k}={v}")).collect());
                }
                let ensure = EnsureSession::named(name)
                    .policy(EnsureSessionPolicy::CreateOnly)
                    .detached(true)
                    .size(TerminalSizeSpec::new(
                        self.config.default_cols,
                        self.config.default_rows,
                    ))
                    .working_directory(cwd.to_string_lossy().into_owned())
                    .process(process);
                facade
                    .ensure_session(ensure)
                    .await
                    .map_err(|err| ToolError::Conflict {
                        tool: "mux_session".to_owned(),
                        message: format!("rmux ensure-session failed: {err}"),
                    })?;
            }
            RmuxTransport::Cli => {
                let shell_cmd = super::format_shell_with_env(command, &sanitized_env);
                let cols_s = self.config.default_cols.to_string();
                let rows_s = self.config.default_rows.to_string();
                let cwd_s = cwd.to_string_lossy().into_owned();
                let (code, _out, err) = self
                    .cli
                    .run(
                        &[
                            "new-session", "-d", "-s", id, "-x", &cols_s, "-y", &rows_s,
                            "-c", &cwd_s, "--", "sh", "-c", &shell_cmd,
                        ],
                        &sanitized_env,
                    )
                    .await?;
                if code != 0 {
                    return Err(ToolError::Conflict {
                        tool: "mux_session".to_owned(),
                        message: format!("rmux new-session failed (exit {code}): {}", err.trim()),
                    });
                }
            }
        }
        let socket_path = match &self.endpoint {
            RmuxEndpoint::UnixSocket(p) => Some(p.clone()),
            _ => None,
        };
        let info = MuxSessionInfo {
            id: id.to_owned(),
            backend: MuxBackendKind::Rmux,
            command: command.to_owned(),
            cwd: cwd.to_path_buf(),
            alive: true,
            socket_path,
            created_at_ms: now_ms(),
        };
        self.sessions.lock().await.insert(
            id.to_owned(),
            RmuxTrackedSession {
                info: info.clone(),
                owner_session: owner_session.map(str::to_owned),
            },
        );
        Ok(info)
    }

    pub(super) async fn send_keys(
        &self,
        id: &str,
        keys: &str,
        enter: bool,
        mode: MuxSendMode,
        owner_session: Option<&str>,
    ) -> ToolsResult<()> {
        {
            let sessions = self.sessions.lock().await;
            let Some(entry) = sessions.get(id) else {
                return Err(ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: id.to_owned(),
                });
            };
            if !owner_matches(entry.owner_session.as_deref(), owner_session) {
                return Err(ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: id.to_owned(),
                });
            }
        }
        let name = Self::session_name(id)?;
        match self.transport().await? {
            RmuxTransport::Sdk(facade) => {
                let session = facade.session(name).await.map_err(|err| ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: format!("{id} ({err})"),
                })?;
                let pane = session.pane(0, 0);
                if matches!(keys, "C-c" | "^C" | "C-d" | "^D") {
                    pane.send_key(keys).await.map_err(sdk_send_err)?;
                } else if !keys.is_empty() {
                    if needs_bridge(keys.len(), mode == MuxSendMode::PasteBuffer) {
                        self.paste_buffer(facade, id, keys).await?;
                    } else {
                        write_chunked(
                            keys.as_bytes(),
                            CHUNK_TARGET_BYTES,
                            CHUNK_YIELD_MS,
                            |chunk| {
                                let text = String::from_utf8_lossy(chunk).into_owned();
                                let pane = pane.clone();
                                async move {
                                    pane.send_text(text).await.map_err(sdk_send_err)?;
                                    Ok(())
                                }
                            },
                        )
                        .await?;
                    }
                }
                if enter {
                    pane.send_key("Enter").await.map_err(sdk_send_err)?;
                }
            }
            RmuxTransport::Cli => {
                let empty = BTreeMap::new();
                if matches!(keys, "C-c" | "^C" | "C-d" | "^D") {
                    let (code, _o, err) =
                        self.cli.run(&["send-keys", "-t", id, keys], &empty).await?;
                    if code != 0 {
                        return Err(ToolError::InvalidInput {
                            tool: "mux_session".to_owned(),
                            message: format!("rmux send-keys {keys} failed: {}", err.trim()),
                        });
                    }
                } else if !keys.is_empty() {
                    self.cli
                        .send_input(&self.scope_root, id, keys, mode)
                        .await?;
                }
                if enter {
                    let (code, _o, err) =
                        self.cli.run(&["send-keys", "-t", id, "Enter"], &empty).await?;
                    if code != 0 {
                        return Err(ToolError::InvalidInput {
                            tool: "mux_session".to_owned(),
                            message: format!("rmux send-keys Enter failed: {}", err.trim()),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// SDK-transport large-payload bridge through a scope-private temp file.
    async fn paste_buffer(&self, facade: Arc<Rmux>, id: &str, keys: &str) -> ToolsResult<()> {
        let bridge = stage_bridge_file(&self.scope_root, id, keys.as_bytes())?;
        let path_str = bridge.path().to_string_lossy().into_owned();
        let run = async {
            facade
                .cmd(["load-buffer", &path_str])
                .await
                .map_err(|err| ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("rmux load-buffer failed: {err}"),
                })?;
            facade
                .cmd(["paste-buffer", "-d", "-t", id])
                .await
                .map_err(|err| ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("rmux paste-buffer failed: {err}"),
                })?;
            Ok(())
        };
        let result = run.await;
        drop(bridge); // 用完即删：remove the staged file immediately.
        result
    }

    pub(super) async fn capture_pane(
        &self,
        id: &str,
        tail_lines: Option<usize>,
        owner_session: Option<&str>,
    ) -> ToolsResult<String> {
        let lines = tail_lines
            .unwrap_or(self.config.default_pane_lines)
            .clamp(1, MAX_PANE_LINES);
        {
            let sessions = self.sessions.lock().await;
            let Some(entry) = sessions.get(id) else {
                return Err(ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: id.to_owned(),
                });
            };
            if !owner_matches(entry.owner_session.as_deref(), owner_session) {
                return Err(ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: id.to_owned(),
                });
            }
        }
        let name = Self::session_name(id)?;
        match self.transport().await? {
            RmuxTransport::Sdk(facade) => {
                let session = facade.session(name).await.map_err(|err| ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: format!("{id} ({err})"),
                })?;
                let pane = session.pane(0, 0);
                let captured = pane
                    .capture_pane()
                    .start(-(lines as i64))
                    .await
                    .map_err(|err| ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: format!("{id} ({err})"),
                    })?;
                Ok(String::from_utf8_lossy(&captured.stdout).into_owned())
            }
            RmuxTransport::Cli => {
                let empty = BTreeMap::new();
                let start_arg = format!("-{lines}");
                let (code, stdout, err) = self
                    .cli
                    .run(&["capture-pane", "-p", "-J", "-t", id, "-S", &start_arg], &empty)
                    .await?;
                if code != 0 {
                    return Err(ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: format!("{id} ({})", err.trim()),
                    });
                }
                Ok(stdout)
            }
        }
    }

    pub(super) async fn list_sessions(
        &self,
        owner_session: Option<&str>,
    ) -> ToolsResult<Vec<MuxSessionInfo>> {
        let names: Vec<String> = match self.transport().await? {
            RmuxTransport::Sdk(facade) => facade
                .list_sessions()
                .await
                .map_err(|err| ToolError::Sandbox(format!("rmux list-sessions failed: {err}")))?
                .into_iter()
                .map(|n| n.to_string())
                .collect(),
            RmuxTransport::Cli => {
                let empty = BTreeMap::new();
                let (code, stdout, err) =
                    self.cli.run(&["list-sessions", "-F", "#{session_name}"], &empty).await?;
                if code != 0 {
                    return Err(ToolError::Sandbox(format!(
                        "rmux list-sessions failed (exit {code}): {}",
                        err.trim()
                    )));
                }
                stdout.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect()
            }
        };
        let mut tracked = self.sessions.lock().await;
        let mut result = Vec::new();
        for name in names {
            if let Some(entry) = tracked.get_mut(&name) {
                entry.info.alive = true;
                if owner_matches(entry.owner_session.as_deref(), owner_session) {
                    result.push(entry.info.clone());
                }
            } else if owner_session.is_none() {
                result.push(MuxSessionInfo {
                    id: name.clone(),
                    backend: MuxBackendKind::Rmux,
                    command: String::new(),
                    cwd: PathBuf::new(),
                    alive: true,
                    socket_path: match &self.endpoint {
                        RmuxEndpoint::UnixSocket(p) => Some(p.clone()),
                        _ => None,
                    },
                    created_at_ms: 0,
                });
            }
        }
        Ok(result)
    }

    pub(super) async fn kill_session(
        &self,
        id: &str,
        owner_session: Option<&str>,
    ) -> ToolsResult<()> {
        {
            let mut sessions = self.sessions.lock().await;
            let Some(entry) = sessions.get(id) else {
                return Err(ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: id.to_owned(),
                });
            };
            if !owner_matches(entry.owner_session.as_deref(), owner_session) {
                return Err(ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: id.to_owned(),
                });
            }
            sessions.remove(id);
        }
        self.kill_remote_session(id).await
    }

    async fn kill_remote_session(&self, id: &str) -> ToolsResult<()> {
        let name = Self::session_name(id)?;
        match self.transport().await? {
            RmuxTransport::Sdk(facade) => {
                let session = facade.session(name).await.map_err(|err| ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: format!("{id} ({err})"),
                })?;
                let _ = session.kill().await;
            }
            RmuxTransport::Cli => {
                let empty = BTreeMap::new();
                let _ = self.cli.run(&["kill-session", "-t", id], &empty).await;
            }
        }
        Ok(())
    }

    pub(super) async fn cleanup_all(&self) -> ToolsResult<()> {
        let ids: Vec<String> = {
            let mut sessions = self.sessions.lock().await;
            std::mem::take(&mut *sessions).into_keys().collect()
        };
        for id in ids {
            let _ = self.kill_remote_session(&id).await;
        }
        Ok(())
    }
}

fn sdk_send_err(err: rmux_sdk::RmuxError) -> ToolError {
    ToolError::InvalidInput {
        tool: "mux_session".to_owned(),
        message: format!("rmux sdk send failed: {err}"),
    }
}
