mod builtin;
mod tool;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::process::Command as TokioCommand;
use tokio::sync::Mutex as AsyncMutex;

use crate::error::{ToolError, ToolsResult};

use builtin::{BuiltinSession, BuiltinWriter, spawn_builtin_session, write_builtin_keys};
pub use tool::MuxSessionTool;

pub const INTERACTIVE_TERMINAL_RULE: &str = "\
[Interactive & Persistent Terminal Rule]\n\
NEVER run bare `gdb`, `r2`, `radare2`, `lldb`, `anvil`, `psql`, `mysql`, `sqlite3`, \
or interactive REPLs (e.g. `python3`, `node`, `irb`) inside one-shot `bash_pty`. \
Always use `mux_session` (`new_session`, `send_keys`, `capture_pane`, `list_sessions`, `kill_session`) \
for stateful interactive sessions, or pass explicit non-interactive batch flags \
(e.g. `gdb -batch`, `r2 -q -c`).";

const MAX_UNIX_SOCK_BYTES: usize = 96;
const DEFAULT_PANE_LINES: usize = 200;
pub(super) const MAX_PANE_LINES: usize = 2000;
const DEFAULT_MAX_BUFFER_BYTES: usize = 1_048_576;
const DEFAULT_COLS: u16 = 120;
const DEFAULT_ROWS: u16 = 24;
const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 10_000;
pub(super) const MAX_WAIT_MS: u64 = 10_000;

static MUX_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MuxBackendKind {
    Tmux,
    BuiltinMux,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MuxConfig {
    pub prefer_tmux: bool,
    pub force_builtin: bool,
    pub tmux_binary: PathBuf,
    pub socket_dir: Option<PathBuf>,
    pub default_pane_lines: usize,
    pub max_buffer_bytes: usize,
    pub default_cols: u16,
    pub default_rows: u16,
    pub command_timeout_ms: u64,
}

impl Default for MuxConfig {
    fn default() -> Self {
        Self {
            prefer_tmux: true,
            force_builtin: false,
            tmux_binary: PathBuf::from("tmux"),
            socket_dir: None,
            default_pane_lines: DEFAULT_PANE_LINES,
            max_buffer_bytes: DEFAULT_MAX_BUFFER_BYTES,
            default_cols: DEFAULT_COLS,
            default_rows: DEFAULT_ROWS,
            command_timeout_ms: DEFAULT_COMMAND_TIMEOUT_MS,
        }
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
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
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

pub fn detect_tmux(binary: &Path) -> bool {
    if binary.as_os_str().is_empty() {
        return false;
    }
    let is_executable = |p: &Path| -> bool {
        if !p.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(p)
                .map(|m| m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
        #[cfg(not(unix))]
        {
            true
        }
    };

    if binary.is_absolute() || binary.components().count() > 1 {
        return is_executable(binary);
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| is_executable(&dir.join(binary)))
}

fn create_private_dir(dir: &Path) -> ToolsResult<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn allocate_tmux_socket_path(
    config: &MuxConfig,
    scope_root: &Path,
) -> ToolsResult<(PathBuf, Option<PathBuf>)> {
    let seq = MUX_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(dir) = &config.socket_dir {
        let candidate = dir.join("mux.sock");
        if candidate.as_os_str().len() <= MAX_UNIX_SOCK_BYTES {
            create_private_dir(dir)?;
            return Ok((candidate, None));
        }
    } else {
        let preferred_dir = scope_root.join(".qioqio").join("mux").join(format!("s-{seq}"));
        let candidate = preferred_dir.join("mux.sock");
        if candidate.as_os_str().len() <= MAX_UNIX_SOCK_BYTES {
            create_private_dir(&preferred_dir)?;
            return Ok((candidate, Some(preferred_dir)));
        }
    }

    let short_dir = std::env::temp_dir().join(format!("qmux-{}-{seq}", std::process::id()));
    let sock = short_dir.join("mux.sock");
    if sock.as_os_str().len() > MAX_UNIX_SOCK_BYTES {
        return Err(ToolError::InvalidInput {
            tool: "mux_session".to_owned(),
            message: format!(
                "tmux socket path '{}' exceeds {MAX_UNIX_SOCK_BYTES}-byte Unix sun_path limit",
                sock.display()
            ),
        });
    }
    create_private_dir(&short_dir)?;
    Ok((sock, Some(short_dir)))
}

fn format_shell_with_env(command: &str, env: &BTreeMap<String, String>) -> String {
    if env.is_empty() {
        return command.to_owned();
    }
    let mut exports = String::new();
    for (k, v) in env {
        if k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !k.is_empty() {
            let escaped = v.replace('\'', "'\"'\"'");
            exports.push_str(&format!("export {k}='{escaped}'; "));
        }
    }
    format!("{exports}{command}")
}

struct TmuxTrackedSession {
    info: MuxSessionInfo,
}

pub struct MuxSessionManager {
    config: MuxConfig,
    backend: MuxBackendKind,
    socket_path: Option<PathBuf>,
    owned_socket_dir: Option<PathBuf>,
    tmux_sessions: AsyncMutex<BTreeMap<String, TmuxTrackedSession>>,
    builtin_sessions: AsyncMutex<BTreeMap<String, BuiltinSession>>,
}

impl MuxSessionManager {
    pub fn new(mut config: MuxConfig, scope_root: impl Into<PathBuf>) -> ToolsResult<Self> {
        let scope_root = scope_root.into();
        config.default_pane_lines = config.default_pane_lines.clamp(1, MAX_PANE_LINES);
        config.default_cols = config.default_cols.max(20);
        config.default_rows = config.default_rows.max(4);
        config.max_buffer_bytes = config.max_buffer_bytes.max(1024);
        config.command_timeout_ms = config.command_timeout_ms.max(200);

        let use_tmux = cfg!(unix)
            && config.prefer_tmux
            && !config.force_builtin
            && detect_tmux(&config.tmux_binary);

        let (backend, socket_path, owned_socket_dir) = if use_tmux {
            let (sock, owned) = allocate_tmux_socket_path(&config, &scope_root)?;
            (MuxBackendKind::Tmux, Some(sock), owned)
        } else {
            (MuxBackendKind::BuiltinMux, None, None)
        };

        Ok(Self {
            config,
            backend,
            socket_path,
            owned_socket_dir,
            tmux_sessions: AsyncMutex::new(BTreeMap::new()),
            builtin_sessions: AsyncMutex::new(BTreeMap::new()),
        })
    }

    pub fn backend_kind(&self) -> MuxBackendKind {
        self.backend
    }

    pub fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    async fn run_tmux(
        &self,
        args: &[&str],
        env: &BTreeMap<String, String>,
    ) -> ToolsResult<(i32, String, String)> {
        let sock = self.socket_path.as_ref().ok_or_else(|| ToolError::InvalidInput {
            tool: "mux_session".to_owned(),
            message: "tmux socket path is not initialized".to_owned(),
        })?;
        let sock_str = sock.to_string_lossy().into_owned();

        let mut cmd = TokioCommand::new(&self.config.tmux_binary);
        cmd.arg("-f").arg("/dev/null").arg("-S").arg(&sock_str);
        cmd.args(args);
        cmd.envs(env);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.kill_on_drop(true);

        let timeout = Duration::from_millis(self.config.command_timeout_ms);
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| ToolError::Timeout {
                tool: "mux_session".to_owned(),
                timeout_ms: self.config.command_timeout_ms,
            })??;

        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        Ok((code, stdout, stderr))
    }

    pub async fn new_session(
        &self,
        id: &str,
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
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

        match self.backend {
            MuxBackendKind::Tmux => self.tmux_new_session(id, command, cwd, env).await,
            MuxBackendKind::BuiltinMux => {
                let mut sessions = self.builtin_sessions.lock().await;
                if sessions.contains_key(id) {
                    return Err(ToolError::Conflict {
                        tool: "mux_session".to_owned(),
                        message: format!("session '{id}' already exists"),
                    });
                }
                let sess = spawn_builtin_session(id, command, cwd, env, &self.config)?;
                let info = sess.info.clone();
                sessions.insert(id.to_owned(), sess);
                Ok(info)
            }
        }
    }

    async fn tmux_new_session(
        &self,
        id: &str,
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> ToolsResult<MuxSessionInfo> {
        let mut sessions = self.tmux_sessions.lock().await;
        if sessions.contains_key(id) {
            return Err(ToolError::Conflict {
                tool: "mux_session".to_owned(),
                message: format!("session '{id}' already exists"),
            });
        }
        if let Some(sock) = &self.socket_path
            && let Some(parent) = sock.parent()
        {
            create_private_dir(parent)?;
        }

        let shell_cmd = format_shell_with_env(command, env);
        let cols_s = self.config.default_cols.to_string();
        let rows_s = self.config.default_rows.to_string();
        let cwd_s = cwd.to_string_lossy().into_owned();
        let (code, _out, err) = self
            .run_tmux(
                &[
                    "new-session",
                    "-d",
                    "-s",
                    id,
                    "-x",
                    &cols_s,
                    "-y",
                    &rows_s,
                    "-c",
                    &cwd_s,
                    "--",
                    "sh",
                    "-c",
                    &shell_cmd,
                ],
                env,
            )
            .await?;

        if code != 0 {
            return Err(ToolError::Conflict {
                tool: "mux_session".to_owned(),
                message: format!("tmux new-session failed (exit {code}): {}", err.trim()),
            });
        }

        let _ = self
            .run_tmux(&["set-option", "-t", id, "remain-on-exit", "on"], env)
            .await;

        let info = MuxSessionInfo {
            id: id.to_owned(),
            backend: MuxBackendKind::Tmux,
            command: command.to_owned(),
            cwd: cwd.to_path_buf(),
            alive: true,
            socket_path: self.socket_path.clone(),
            created_at_ms: now_ms(),
        };
        sessions.insert(id.to_owned(), TmuxTrackedSession { info: info.clone() });
        Ok(info)
    }

    pub async fn send_keys(&self, id: &str, keys: &str, enter: bool) -> ToolsResult<()> {
        validate_session_id(id)?;
        match self.backend {
            MuxBackendKind::Tmux => self.tmux_send_keys(id, keys, enter).await,
            MuxBackendKind::BuiltinMux => {
                let (writer, is_pty) = {
                    let mut sessions = self.builtin_sessions.lock().await;
                    let sess = sessions.get_mut(id).ok_or_else(|| ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: id.to_owned(),
                    })?;
                    if !sess.check_alive() {
                        return Err(ToolError::Conflict {
                            tool: "mux_session".to_owned(),
                            message: format!("session '{id}' has already exited"),
                        });
                    }
                    let writer = match &sess.writer {
                        BuiltinWriter::Pty(w) => BuiltinWriter::Pty(Arc::clone(w)),
                        BuiltinWriter::Pipe(w) => BuiltinWriter::Pipe(Arc::clone(w)),
                    };
                    (writer, sess.is_pty)
                };
                write_builtin_keys(writer, is_pty, keys, enter).await
            }
        }
    }

    async fn tmux_send_keys(&self, id: &str, keys: &str, enter: bool) -> ToolsResult<()> {
        {
            let sessions = self.tmux_sessions.lock().await;
            if !sessions.contains_key(id) {
                return Err(ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: id.to_owned(),
                });
            }
        }
        let empty_env = BTreeMap::new();
        if matches!(keys, "C-c" | "^C") {
            let (code, _o, err) = self
                .run_tmux(&["send-keys", "-t", id, "C-c"], &empty_env)
                .await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("tmux send-keys C-c failed: {}", err.trim()),
                });
            }
        } else if !keys.is_empty() {
            let (code, _o, err) = self
                .run_tmux(&["send-keys", "-l", "-t", id, "--", keys], &empty_env)
                .await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("tmux send-keys failed: {}", err.trim()),
                });
            }
        }
        if enter {
            let (code, _o, err) = self
                .run_tmux(&["send-keys", "-t", id, "Enter"], &empty_env)
                .await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("tmux send-keys Enter failed: {}", err.trim()),
                });
            }
        }
        Ok(())
    }

    pub async fn capture_pane(&self, id: &str, tail_lines: Option<usize>) -> ToolsResult<String> {
        validate_session_id(id)?;
        let lines = tail_lines
            .unwrap_or(self.config.default_pane_lines)
            .clamp(1, MAX_PANE_LINES);

        match self.backend {
            MuxBackendKind::Tmux => {
                {
                    let sessions = self.tmux_sessions.lock().await;
                    if !sessions.contains_key(id) {
                        return Err(ToolError::NotFound {
                            tool: "mux_session".to_owned(),
                            target: id.to_owned(),
                        });
                    }
                }
                let start_arg = format!("-{lines}");
                let empty_env = BTreeMap::new();
                let (code, stdout, err) = self
                    .run_tmux(
                        &["capture-pane", "-p", "-J", "-t", id, "-S", &start_arg],
                        &empty_env,
                    )
                    .await?;
                if code != 0 {
                    return Err(ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: format!("{id} ({})", err.trim()),
                    });
                }
                let trimmed = stdout.trim_end_matches('\n');
                let all_lines: Vec<&str> = trimmed.split('\n').collect();
                let start = all_lines.len().saturating_sub(lines);
                Ok(all_lines[start..].join("\n"))
            }
            MuxBackendKind::BuiltinMux => {
                let buf = {
                    let sessions = self.builtin_sessions.lock().await;
                    let sess = sessions.get(id).ok_or_else(|| ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: id.to_owned(),
                    })?;
                    Arc::clone(&sess.buffer)
                };
                let guard = buf.lock().map_err(|_| ToolError::Conflict {
                    tool: "mux_session".to_owned(),
                    message: "session buffer lock poisoned".to_owned(),
                })?;
                Ok(guard.tail_lines(lines))
            }
        }
    }

    pub async fn list_sessions(&self) -> ToolsResult<Vec<MuxSessionInfo>> {
        match self.backend {
            MuxBackendKind::Tmux => {
                let empty_env = BTreeMap::new();
                let (code, stdout, stderr) = self
                    .run_tmux(
                        &[
                            "list-sessions",
                            "-F",
                            "#{session_name}\t#{pane_dead}\t#{pane_current_command}",
                        ],
                        &empty_env,
                    )
                    .await?;
                let mut tracked = self.tmux_sessions.lock().await;
                if code != 0 {
                    let lower = stderr.to_ascii_lowercase();
                    if lower.contains("no server running")
                        || lower.contains("no sessions")
                        || lower.contains("failed to connect")
                        || lower.contains("no such file")
                    {
                        return Ok(Vec::new());
                    }
                    return Err(ToolError::Sandbox(format!(
                        "tmux list-sessions failed (exit {code}): {}",
                        stderr.trim()
                    )));
                }
                let mut result = Vec::new();
                for line in stdout.lines().filter(|l| !l.trim().is_empty()) {
                    let mut cols = line.split('\t');
                    let Some(name) = cols.next().map(str::trim) else {
                        continue;
                    };
                    let pane_dead = cols.next().map(str::trim) == Some("1");
                    let cur_cmd = cols.next().map(str::trim).unwrap_or("");
                    if let Some(entry) = tracked.get_mut(name) {
                        entry.info.alive = !pane_dead;
                        result.push(entry.info.clone());
                    } else {
                        result.push(MuxSessionInfo {
                            id: name.to_owned(),
                            backend: MuxBackendKind::Tmux,
                            command: cur_cmd.to_owned(),
                            cwd: PathBuf::new(),
                            alive: !pane_dead,
                            socket_path: self.socket_path.clone(),
                            created_at_ms: 0,
                        });
                    }
                }
                Ok(result)
            }
            MuxBackendKind::BuiltinMux => {
                let mut sessions = self.builtin_sessions.lock().await;
                let mut result = Vec::with_capacity(sessions.len());
                for sess in sessions.values_mut() {
                    sess.check_alive();
                    result.push(sess.info.clone());
                }
                Ok(result)
            }
        }
    }

    pub async fn kill_session(&self, id: &str) -> ToolsResult<()> {
        validate_session_id(id)?;
        match self.backend {
            MuxBackendKind::Tmux => {
                let mut sessions = self.tmux_sessions.lock().await;
                if sessions.remove(id).is_none() {
                    return Err(ToolError::NotFound {
                        tool: "mux_session".to_owned(),
                        target: id.to_owned(),
                    });
                }
                let empty_env = BTreeMap::new();
                let _ = self.run_tmux(&["kill-session", "-t", id], &empty_env).await;
                if sessions.is_empty() {
                    let _ = self.run_tmux(&["kill-server"], &empty_env).await;
                    self.cleanup_socket_files();
                }
                Ok(())
            }
            MuxBackendKind::BuiltinMux => {
                let removed = {
                    let mut sessions = self.builtin_sessions.lock().await;
                    sessions.remove(id)
                };
                let mut sess = removed.ok_or_else(|| ToolError::NotFound {
                    tool: "mux_session".to_owned(),
                    target: id.to_owned(),
                })?;
                sess.kill().await;
                Ok(())
            }
        }
    }

    pub async fn cleanup_all(&self) -> ToolsResult<()> {
        match self.backend {
            MuxBackendKind::Tmux => {
                let ids: Vec<String> = {
                    let mut sessions = self.tmux_sessions.lock().await;
                    std::mem::take(&mut *sessions).into_keys().collect()
                };
                let empty_env = BTreeMap::new();
                for id in ids {
                    let _ = self
                        .run_tmux(&["kill-session", "-t", &id], &empty_env)
                        .await;
                }
                let _ = self.run_tmux(&["kill-server"], &empty_env).await;
                self.cleanup_socket_files();
                Ok(())
            }
            MuxBackendKind::BuiltinMux => {
                let drained: Vec<BuiltinSession> = {
                    let mut sessions = self.builtin_sessions.lock().await;
                    std::mem::take(&mut *sessions).into_values().collect()
                };
                for mut sess in drained {
                    sess.kill().await;
                }
                Ok(())
            }
        }
    }

    fn cleanup_socket_files(&self) {
        if let Some(sock) = &self.socket_path {
            let _ = fs::remove_file(sock);
        }
        if let Some(dir) = &self.owned_socket_dir {
            let _ = fs::remove_dir_all(dir);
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
        if self.backend == MuxBackendKind::Tmux
            && let Some(sock) = &self.socket_path
        {
            if sock.exists() {
                let _ = std::process::Command::new(&self.config.tmux_binary)
                    .arg("-f")
                    .arg("/dev/null")
                    .arg("-S")
                    .arg(sock)
                    .arg("kill-server")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            self.cleanup_socket_files();
        }
    }
}
