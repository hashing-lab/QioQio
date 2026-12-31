//! `mux_session`: persistent interactive terminal sessions over host `tmux`,
//! host `rmux` (daemon-backed `rmux-sdk`, CLI fallback), or the built-in
//! pure-Rust `rightkit-pty` + `vt100` fallback.

mod background_jobs;
mod builtin;
mod chunked_io;
mod rmux_backend;
mod rmux_cli;
mod routing;
mod tmux;
mod tool;
mod wait;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;

use crate::error::{ToolError, ToolsResult};

pub use background_jobs::{
    AutoDetachConfig, BackgroundJobSnapshot, BashRunOrDetach, pin_persistent_background_pid,
    unpin_persistent_background_pid, validate_tool_env_overrides,
};
pub(crate) use builtin::kill_unix_process_group;
use builtin::{BuiltinSession, BuiltinWriter, spawn_builtin_session, write_builtin_keys};
use rmux_backend::RmuxBackend;
use rmux_sdk::RmuxEndpoint;
use tmux::TmuxBackend;
pub use tool::MuxSessionTool;
pub use wait::WaitForOutcome;
pub use routing::{describe_active_backend, detect_rmux, detect_tmux, resolve_backend_kind, rmux_host_available};
use routing::{MUX_SEQ, allocate_scope_sockets, create_private_dir};

pub const INTERACTIVE_TERMINAL_RULE: &str = "\
[Interactive & Persistent Terminal Rule]\n\
NEVER run bare `gdb`, `gdb-multiarch`, `r2`, `radare2`, `rizin`, `lldb`, `anvil`, `psql`, `mysql`, `sqlite3`, \
or interactive REPLs (e.g. `python3`, `node`, `irb`) inside one-shot `bash_pty`. \
Always use `mux_session` (`new_session`, `send_keys`, `capture_pane`, `wait_for`, \
`list_sessions`, `kill_session`) for stateful interactive sessions AND for persistent \
background services, listeners, port forwards/tunnels, relays, or interactive SSH shells \
(instead of fragile `nohup`/`setsid ... &` in `bash_pty`), or pass explicit \
non-interactive batch flags (e.g. `gdb -batch`, `rizin -q -c`, `r2 -q -c`).";

const DEFAULT_PANE_LINES: usize = 200;
pub(super) const MAX_PANE_LINES: usize = 2000;
const DEFAULT_MAX_BUFFER_BYTES: usize = 1_048_576;
const DEFAULT_COLS: u16 = 120;
const DEFAULT_ROWS: u16 = 24;
const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 10_000;
pub const DEFAULT_MAX_WAIT_FOR_MS: u64 = 60_000;
pub(super) const MAX_WAIT_MS: u64 = 10_000;

/// Backend selection. `Auto` routes by host availability: Unix prefers host
/// `tmux`, then host `rmux`, then the built-in mux; Windows prefers host
/// `rmux` (native ConPTY + named pipe), then `tmux`, then built-in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MuxBackendKind {
    #[default]
    Auto,
    Tmux,
    Rmux,
    Builtin,
}

/// Large-input transport for `send_keys`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MuxSendMode {
    /// Chunked literal keys; payloads over 3 KiB automatically bridge through
    /// the multiplexer buffer (`load-buffer` / `paste-buffer -d`).
    #[default]
    Auto,
    /// Always bridge through the buffer, regardless of payload size.
    PasteBuffer,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MuxConfig {
    pub prefer_tmux: bool,
    pub force_builtin: bool,
    #[serde(default)]
    pub backend: MuxBackendKind,
    pub tmux_binary: PathBuf,
    #[serde(default = "default_rmux_binary")]
    pub rmux_binary: PathBuf,
    pub socket_dir: Option<PathBuf>,
    pub default_pane_lines: usize,
    pub max_buffer_bytes: usize,
    pub default_cols: u16,
    pub default_rows: u16,
    pub command_timeout_ms: u64,
    #[serde(default = "default_max_wait_for_ms")]
    pub max_wait_for_ms: u64,
}

fn default_rmux_binary() -> PathBuf {
    PathBuf::from("rmux")
}

fn default_max_wait_for_ms() -> u64 {
    DEFAULT_MAX_WAIT_FOR_MS
}

impl Default for MuxConfig {
    fn default() -> Self {
        Self {
            prefer_tmux: true,
            force_builtin: false,
            backend: MuxBackendKind::Auto,
            tmux_binary: PathBuf::from("tmux"),
            rmux_binary: default_rmux_binary(),
            socket_dir: None,
            default_pane_lines: DEFAULT_PANE_LINES,
            max_buffer_bytes: DEFAULT_MAX_BUFFER_BYTES,
            default_cols: DEFAULT_COLS,
            default_rows: DEFAULT_ROWS,
            command_timeout_ms: DEFAULT_COMMAND_TIMEOUT_MS,
            max_wait_for_ms: DEFAULT_MAX_WAIT_FOR_MS,
        }
    }
}

impl MuxConfig {
    /// Derives a safe `max_wait_for_ms` ceiling strictly below an outer tool-execution or wall
    /// timeout so `wait_for` returns its live pane snapshot before the caller's hard timeout fires.
    pub fn with_outer_tool_timeout_ms(mut self, outer_timeout_ms: u64) -> Self {
        if outer_timeout_ms > 0 {
            let margin_ms = (outer_timeout_ms / 10).clamp(1_000, 5_000);
            let budget_ms = outer_timeout_ms.saturating_sub(margin_ms).max(50);
            self.max_wait_for_ms = self.max_wait_for_ms.min(budget_ms);
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuxSessionInfo {
    pub id: String,
    pub backend: MuxBackendKind,
    pub command: String,
    pub cwd: PathBuf,
    pub alive: bool,
    pub socket_path: Option<PathBuf>,
    pub created_at_ms: u64,
}

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn validate_session_id(id: &str) -> ToolsResult<()> {
    if id.is_empty() || id.len() > 64 {
        return Err(ToolError::InvalidInput {
            tool: "mux_session".to_owned(),
            message: "session_id must be between 1 and 64 characters".to_owned(),
        });
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(ToolError::InvalidInput {
            tool: "mux_session".to_owned(),
            message: format!(
                "invalid session_id '{id}': only [A-Za-z0-9_.-] characters are allowed"
            ),
        });
    }
    Ok(())
}

pub(super) fn owner_matches(session_owner: Option<&str>, caller_owner: Option<&str>) -> bool {
    match (session_owner, caller_owner) {
        (Some(s), Some(c)) => s == c,
        _ => true,
    }
}

pub(super) fn format_shell_with_env(command: &str, env: &BTreeMap<String, String>) -> String {
    if env.is_empty() {
        return command.to_owned();
    }
    let mut exports = String::new();
    for (k, v) in env {
        if k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !k.is_empty()
            && !qioqio_sandbox::should_strip_secret_env_key(k)
        {
            let escaped = v.replace('\'', "'\"'\"'");
            exports.push_str(&format!("export {k}='{escaped}'; "));
        }
    }
    format!("{exports}{command}")
}

enum BackendImpl {
    Tmux(Box<TmuxBackend>),
    Rmux(Arc<RmuxBackend>),
    Builtin,
}

pub struct MuxSessionManager {
    config: MuxConfig,
    backend: MuxBackendKind,
    backend_impl: BackendImpl,
    builtin_sessions: AsyncMutex<BTreeMap<String, BuiltinSession>>,
    preserve_on_drop: AtomicBool,
}

impl MuxSessionManager {
    pub fn new(mut config: MuxConfig, scope_root: impl Into<PathBuf>) -> ToolsResult<Self> {
        let scope_root = scope_root.into();
        config.default_pane_lines = config.default_pane_lines.clamp(1, MAX_PANE_LINES);
        config.default_cols = config.default_cols.max(20);
        config.default_rows = config.default_rows.max(4);
        config.max_buffer_bytes = config.max_buffer_bytes.max(1024);
        config.command_timeout_ms = config.command_timeout_ms.max(200);
        config.max_wait_for_ms = config.max_wait_for_ms.max(50);

        let backend = resolve_backend_kind(&config);
        let backend_impl = match backend {
            MuxBackendKind::Tmux => {
                let (sock, _rmux_sock, owned) = allocate_scope_sockets(&config, &scope_root)?;
                BackendImpl::Tmux(Box::new(TmuxBackend::new(&config, sock, owned, scope_root)))
            }
            MuxBackendKind::Rmux => {
                let (_tmux_sock, rmux_sock, owned) = allocate_scope_sockets(&config, &scope_root)?;
                let endpoint = if cfg!(unix) {
                    RmuxEndpoint::UnixSocket(rmux_sock)
                } else {
                    let seq = MUX_SEQ.fetch_add(1, Ordering::Relaxed);
                    RmuxEndpoint::WindowsPipe(format!(
                        "\\\\.\\pipe\\qioqio-rmux-{}-{seq}",
                        std::process::id()
                    ))
                };
                if let Some(dir) = owned {
                    // The rmux daemon owns its socket lifecycle; we only
                    // ensure the private directory exists for staging.
                    create_private_dir(&dir)?;
                }
                BackendImpl::Rmux(Arc::new(RmuxBackend::new(&config, endpoint, scope_root)))
            }
            MuxBackendKind::Builtin | MuxBackendKind::Auto => BackendImpl::Builtin,
        };

        Ok(Self {
            config,
            backend,
            backend_impl,
            builtin_sessions: AsyncMutex::new(BTreeMap::new()),
            preserve_on_drop: AtomicBool::new(false),
        })
    }

    /// Controls whether external multiplexer sessions (`tmux`/`rmux`) stay alive
    /// when this manager is dropped (used for graceful subagent handoffs so long-running
    /// scripts and tunnels survive worker rotation).
    pub fn set_preserve_on_drop(&self, preserve: bool) {
        self.preserve_on_drop.store(preserve, Ordering::Relaxed);
    }

    pub fn preserve_on_drop(&self) -> bool {
        self.preserve_on_drop.load(Ordering::Relaxed)
    }

    /// Formats a concise handoff manifest of any surviving external mux sessions
    /// (`tmux` / `rmux`) so a leader or successor worker can inspect or manage them.
    pub async fn live_handoff_manifest(&self) -> Option<String> {
        let sessions = self.list_sessions().await.ok()?;
        let live: Vec<&MuxSessionInfo> = sessions
            .iter()
            .filter(|s| s.alive && s.backend != MuxBackendKind::Builtin)
            .collect();
        if live.is_empty() {
            return None;
        }
        let mut out = String::from("[Preserved Live Sessions]\n");
        if let Some(sock) = self.socket_path() {
            out.push_str(&format!("mux_socket: {}\n", sock.display()));
        }
        for s in &live {
            let cmd_preview: String = s.command.chars().take(140).collect();
            out.push_str(&format!(
                "- session_id={} backend={:?} cwd={} cmd={}\n",
                s.id,
                s.backend,
                s.cwd.display(),
                cmd_preview
            ));
        }
        if matches!(self.backend, MuxBackendKind::Tmux)
            && let Some(sock) = self.socket_path()
        {
            out.push_str(&format!(
                "Inspect/manage from successor via: tmux -S '{}' capture-pane -pt <session_id> -S -50 | tmux -S '{}' kill-session -t <session_id>",
                sock.display(),
                sock.display()
            ));
        }
        Some(out)
    }

    pub fn config(&self) -> &MuxConfig {
        &self.config
    }

    pub fn max_wait_for_ms(&self) -> u64 {
        self.config.max_wait_for_ms
    }

    pub fn backend_kind(&self) -> MuxBackendKind {
        self.backend
    }

    pub fn active_backend_description(&self) -> &'static str {
        describe_active_backend(self.backend)
    }

    pub fn socket_path(&self) -> Option<&Path> {
        match &self.backend_impl {
            BackendImpl::Tmux(b) => Some(b.socket_path.as_path()),
            BackendImpl::Rmux(b) => match b.endpoint() {
                RmuxEndpoint::UnixSocket(p) => Some(p.as_path()),
                _ => None,
            },
            BackendImpl::Builtin => None,
        }
    }

    fn rmux_backend(&self) -> Option<&RmuxBackend> {
        match &self.backend_impl {
            BackendImpl::Rmux(b) => Some(b),
            _ => None,
        }
    }

    pub async fn new_session(
        &self,
        id: &str,
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> ToolsResult<MuxSessionInfo> {
        self.new_session_for_session(id, command, cwd, env, None)
            .await
    }

    pub async fn new_session_for_session(
        &self,
        id: &str,
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        owner_session: Option<&str>,
    ) -> ToolsResult<MuxSessionInfo> {
        validate_session_id(id)?;
        if command.trim().is_empty() {
            return Err(ToolError::InvalidInput {
                tool: "mux_session".to_owned(),
                message: "command must not be empty".to_owned(),
            });
        }
        if !cwd.is_dir() {
            return Err(ToolError::InvalidInput {
                tool: "mux_session".to_owned(),
                message: format!("cwd '{}' is not a directory", cwd.display()),
            });
        }
        match &self.backend_impl {
            BackendImpl::Tmux(b) => {
                b.new_session(id, command, cwd, env, owner_session).await
            }
            BackendImpl::Rmux(b) => {
                b.new_session(id, command, cwd, env, owner_session).await
            }
            BackendImpl::Builtin => {
                let mut sessions = self.builtin_sessions.lock().await;
                if sessions.contains_key(id) {
                    return Err(ToolError::Conflict {
                        tool: "mux_session".to_owned(),
                        message: format!("session '{id}' already exists"),
                    });
                }
                let mut sess = spawn_builtin_session(id, command, cwd, env, &self.config)?;
                sess.owner_session = owner_session.map(str::to_owned);
                let info = sess.info.clone();
                sessions.insert(id.to_owned(), sess);
                Ok(info)
            }
        }
    }

    pub async fn send_keys(&self, id: &str, keys: &str, enter: bool) -> ToolsResult<()> {
        self.send_keys_with_mode(id, keys, enter, MuxSendMode::Auto)
            .await
    }

    pub(super) async fn has_builtin_session(&self, id: &str) -> bool {
        self.builtin_sessions.lock().await.contains_key(id)
    }

    /// Returns `Some(Some(exit_code))` if `id` is an exited builtin session, `Some(None)` if it
    /// is a live builtin session, or `None` if `id` is not a builtin session (or not owned).
    pub(super) async fn builtin_exit_state(
        &self,
        id: &str,
        owner_session: Option<&str>,
    ) -> Option<Option<i32>> {
        let mut sessions = self.builtin_sessions.lock().await;
        let sess = sessions.get_mut(id)?;
        if !owner_matches(sess.owner_session.as_deref(), owner_session) {
            return None;
        }
        if sess.check_alive() {
            Some(None)
        } else {
            Some(Some(sess.exit_code.unwrap_or(0)))
        }
    }

    pub async fn send_keys_with_mode(
        &self,
        id: &str,
        keys: &str,
        enter: bool,
        mode: MuxSendMode,
    ) -> ToolsResult<()> {
        self.send_keys_with_mode_for_session(id, keys, enter, mode, None)
            .await
    }

    pub async fn send_keys_with_mode_for_session(
        &self,
        id: &str,
        keys: &str,
        enter: bool,
        mode: MuxSendMode,
        owner_session: Option<&str>,
    ) -> ToolsResult<()> {
        validate_session_id(id)?;
        let builtin_target = {
            let mut sessions = self.builtin_sessions.lock().await;
            if let Some(sess) = sessions.get_mut(id) {
                if !owner_matches(sess.owner_session.as_deref(), owner_session) {
                    return Err(ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: id.to_owned(),
                    });
                }
                if !sess.check_alive() {
                    return Err(ToolError::Conflict {
                        tool: "mux_session".to_owned(),
                        message: format!("session '{id}' has already exited"),
                    });
                }
                let Some(ref raw_writer) = sess.writer else {
                    return Err(ToolError::Conflict {
                        tool: "mux_session".to_owned(),
                        message: format!("session '{id}' writer is closed"),
                    });
                };
                let writer = match raw_writer {
                    BuiltinWriter::Pty(w) => BuiltinWriter::Pty(Arc::clone(w)),
                    BuiltinWriter::Pipe(w) => BuiltinWriter::Pipe(Arc::clone(w)),
                };
                Some((writer, sess.is_pty))
            } else {
                None
            }
        };
        if let Some((writer, is_pty)) = builtin_target {
            return write_builtin_keys(writer, is_pty, keys, enter, mode).await;
        }
        match &self.backend_impl {
            BackendImpl::Tmux(b) => b.send_keys(id, keys, enter, mode, owner_session).await,
            BackendImpl::Rmux(b) => b.send_keys(id, keys, enter, mode, owner_session).await,
            BackendImpl::Builtin => Err(ToolError::NotFound {
                tool: "mux_session".to_owned(),
                target: id.to_owned(),
            }),
        }
    }

    pub async fn capture_pane(&self, id: &str, tail_lines: Option<usize>) -> ToolsResult<String> {
        self.capture_pane_for_session(id, tail_lines, None).await
    }

    pub async fn capture_pane_for_session(
        &self,
        id: &str,
        tail_lines: Option<usize>,
        owner_session: Option<&str>,
    ) -> ToolsResult<String> {
        validate_session_id(id)?;
        let lines = tail_lines
            .unwrap_or(self.config.default_pane_lines)
            .clamp(1, MAX_PANE_LINES);
        let builtin_output = {
            let sessions = self.builtin_sessions.lock().await;
            if let Some(sess) = sessions.get(id) {
                if !owner_matches(sess.owner_session.as_deref(), owner_session) {
                    return Err(ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: id.to_owned(),
                    });
                }
                Some(Arc::clone(&sess.output))
            } else {
                None
            }
        };
        if let Some(output) = builtin_output {
            let guard = output.lock().map_err(|_| ToolError::Conflict {
                tool: "mux_session".to_owned(),
                message: "session output lock poisoned".to_owned(),
            })?;
            return Ok(guard.capture(lines));
        }
        match &self.backend_impl {
            BackendImpl::Tmux(b) => b.capture_pane(id, Some(lines), owner_session).await,
            BackendImpl::Rmux(b) => b.capture_pane(id, Some(lines), owner_session).await,
            BackendImpl::Builtin => Err(ToolError::NotFound {
                tool: "mux_session".to_owned(),
                target: id.to_owned(),
            }),
        }
    }

    pub async fn list_sessions(&self) -> ToolsResult<Vec<MuxSessionInfo>> {
        self.list_sessions_for_session(None).await
    }

    pub async fn list_sessions_for_session(
        &self,
        owner_session: Option<&str>,
    ) -> ToolsResult<Vec<MuxSessionInfo>> {
        let mut result = match &self.backend_impl {
            BackendImpl::Tmux(b) => b.list_sessions(owner_session).await?,
            BackendImpl::Rmux(b) => b.list_sessions(owner_session).await?,
            BackendImpl::Builtin => Vec::new(),
        };
        let mut sessions = self.builtin_sessions.lock().await;
        for sess in sessions.values_mut() {
            if !owner_matches(sess.owner_session.as_deref(), owner_session) {
                continue;
            }
            sess.check_alive();
            if !result.iter().any(|existing| existing.id == sess.info.id) {
                result.push(sess.info.clone());
            }
        }
        Ok(result)
    }

    pub async fn kill_session(&self, id: &str) -> ToolsResult<()> {
        self.kill_session_for_session(id, None).await
    }

    pub async fn kill_session_for_session(
        &self,
        id: &str,
        owner_session: Option<&str>,
    ) -> ToolsResult<()> {
        validate_session_id(id)?;
        let removed_builtin = {
            let mut sessions = self.builtin_sessions.lock().await;
            if let Some(sess) = sessions.get(id) {
                if !owner_matches(sess.owner_session.as_deref(), owner_session) {
                    return Err(ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: id.to_owned(),
                    });
                }
                sessions.remove(id)
            } else {
                None
            }
        };
        if let Some(mut sess) = removed_builtin {
            sess.kill().await;
            return Ok(());
        }
        match &self.backend_impl {
            BackendImpl::Tmux(b) => b.kill_session(id, owner_session).await,
            BackendImpl::Rmux(b) => b.kill_session(id, owner_session).await,
            BackendImpl::Builtin => Err(ToolError::NotFound {
                tool: "mux_session".to_owned(),
                target: id.to_owned(),
            }),
        }
    }

    pub async fn cleanup_all(&self) -> ToolsResult<()> {
        let drained: Vec<BuiltinSession> = {
            let mut sessions = self.builtin_sessions.lock().await;
            std::mem::take(&mut *sessions).into_values().collect()
        };
        for mut sess in drained {
            sess.kill().await;
        }
        match &self.backend_impl {
            BackendImpl::Tmux(b) => b.cleanup_all().await,
            BackendImpl::Rmux(b) => b.cleanup_all().await,
            BackendImpl::Builtin => Ok(()),
        }
    }
}

impl Drop for MuxSessionManager {
    fn drop(&mut self) {
        if let Ok(mut sessions) = self.builtin_sessions.try_lock() {
            for sess in sessions.values_mut() {
                for task in sess.reader_tasks.drain(..) {
                    task.abort();
                }
            }
            sessions.clear();
        }
        if self.preserve_on_drop.load(Ordering::Relaxed) {
            return;
        }
        match &self.backend_impl {
            BackendImpl::Tmux(b) => b.force_kill_server(),
            BackendImpl::Rmux(b) => {
                // Daemon-backed teardown is async; spawn a detached best-effort
                // cleanup so sessions and child processes never outlive us.
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let backend = Arc::clone(b);
                    handle.spawn(async move {
                        let _ = backend.cleanup_all().await;
                    });
                }
            }
            BackendImpl::Builtin => {}
        }
    }
}
