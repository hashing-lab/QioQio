//! Host `tmux` backend: private per-scope server socket (`-S`), chunked
//! literal `send-keys`, and the temp-file `load-buffer` / `paste-buffer -d`
//! bridge for payloads that would otherwise hit the kernel TTY line limits.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command as TokioCommand;
use tokio::sync::Mutex as AsyncMutex;

use crate::error::{ToolError, ToolsResult};

use super::chunked_io::{
    CHUNK_TARGET_BYTES, CHUNK_YIELD_MS, needs_bridge, stage_bridge_file, write_chunked,
};
use super::{
    MAX_PANE_LINES, MuxBackendKind, MuxConfig, MuxSendMode, MuxSessionInfo, now_ms, owner_matches,
    validate_session_id,
};

#[derive(Clone, Debug)]
pub(super) struct TmuxTrackedSession {
    pub(super) info: MuxSessionInfo,
    pub(super) owner_session: Option<String>,
}

pub(super) struct TmuxBackend {
    config: MuxConfig,
    pub(super) socket_path: PathBuf,
    pub(super) owned_socket_dir: Option<PathBuf>,
    pub(super) scope_root: PathBuf,
    pub(super) sessions: AsyncMutex<BTreeMap<String, TmuxTrackedSession>>,
}

impl TmuxBackend {
    pub(super) fn new(
        config: &MuxConfig,
        socket_path: PathBuf,
        owned_socket_dir: Option<PathBuf>,
        scope_root: PathBuf,
    ) -> Self {
        Self {
            config: config.clone(),
            socket_path,
            owned_socket_dir,
            scope_root,
            sessions: AsyncMutex::new(BTreeMap::new()),
        }
    }

    pub(super) async fn run(
        &self,
        args: &[&str],
        env: &BTreeMap<String, String>,
    ) -> ToolsResult<(i32, String, String)> {
        let sock_str = self.socket_path.to_string_lossy().into_owned();
        let mut cmd = TokioCommand::new(&self.config.tmux_binary);
        cmd.arg("-f").arg("/dev/null").arg("-S").arg(&sock_str);
        cmd.args(args);
        for (k, _) in std::env::vars() {
            if qioqio_sandbox::should_strip_secret_env_key(&k) {
                cmd.env_remove(&k);
            }
        }
        for (k, v) in env {
            if !qioqio_sandbox::should_strip_secret_env_key(k) {
                cmd.env(k, v);
            }
        }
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

    pub(super) async fn new_session(
        &self,
        id: &str,
        command: &str,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        owner_session: Option<&str>,
    ) -> ToolsResult<MuxSessionInfo> {
        validate_session_id(id)?;
        let mut sessions = self.sessions.lock().await;
        if let Some(existing) = sessions.get(id) {
            if !owner_matches(existing.owner_session.as_deref(), owner_session) {
                return Err(ToolError::Conflict {
                    tool: "mux_session".to_owned(),
                    message: format!("session '{id}' already exists"),
                });
            }
            // If a same-owner session's pane is already dead (remain-on-exit) or vanished,
            // auto-reap it so callers can restart failed processes under the same session_id
            // without burning an extra kill_session round-trip.
            let empty_env = BTreeMap::new();
            let (chk_code, chk_out, _) = self
                .run(&["display-message", "-p", "-t", id, "#{pane_dead}"], &empty_env)
                .await
                .unwrap_or((-1, String::new(), String::new()));
            let is_dead_or_gone = chk_code != 0 || chk_out.trim() == "1";
            if !is_dead_or_gone {
                return Err(ToolError::Conflict {
                    tool: "mux_session".to_owned(),
                    message: format!("session '{id}' already exists"),
                });
            }
            let _ = self.run(&["kill-session", "-t", id], &empty_env).await;
            sessions.remove(id);
        }
        if let Some(parent) = self.socket_path.parent() {
            super::routing::create_private_dir(parent)?;
        }

        let shell_cmd = super::format_shell_with_env(command, env);
        let cols_s = self.config.default_cols.to_string();
        let rows_s = self.config.default_rows.to_string();
        let cwd_s = cwd.to_string_lossy().into_owned();
        let (code, _out, err) = self
            .run(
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
                    ";",
                    "set-option",
                    "-t",
                    id,
                    "remain-on-exit",
                    "on",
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

        let info = MuxSessionInfo {
            id: id.to_owned(),
            backend: MuxBackendKind::Tmux,
            command: command.to_owned(),
            cwd: cwd.to_path_buf(),
            alive: true,
            socket_path: Some(self.socket_path.clone()),
            created_at_ms: now_ms(),
        };
        sessions.insert(
            id.to_owned(),
            TmuxTrackedSession {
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
        let empty_env = BTreeMap::new();
        if matches!(keys, "C-c" | "^C" | "C-d" | "^D") {
            let (code, _o, err) = self.run(&["send-keys", "-t", id, keys], &empty_env).await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("tmux send-keys {keys} failed: {}", err.trim()),
                });
            }
        } else if !keys.is_empty() {
            if needs_bridge(keys.len(), mode == MuxSendMode::PasteBuffer) {
                self.paste_buffer(id, keys).await?;
            } else {
                self.chunked_send_keys(id, keys, &empty_env).await?;
            }
        }
        if enter {
            let (code, _o, err) = self.run(&["send-keys", "-t", id, "Enter"], &empty_env).await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("tmux send-keys Enter failed: {}", err.trim()),
                });
            }
        }
        Ok(())
    }

    /// Splits literal input into `<= 512`-byte UTF-8 aligned slices, one
    /// flushed `send-keys -l` invocation per slice with a `2 ms` async yield
    /// between them, so canonical-mode TTY buffers never see an oversized
    /// single line and truncate it.
    async fn chunked_send_keys(
        &self,
        id: &'_ str,
        keys: &'_ str,
        empty_env: &BTreeMap<String, String>,
    ) -> ToolsResult<()> {
        write_chunked(keys.as_bytes(), CHUNK_TARGET_BYTES, CHUNK_YIELD_MS, |chunk| {
            let text = String::from_utf8_lossy(chunk).into_owned();
            async move {
                let (code, _o, err) = self
                    .run(&["send-keys", "-l", "-t", id, "--", &text], empty_env)
                    .await?;
                if code != 0 {
                    return Err(ToolError::InvalidInput {
                        tool: "mux_session".to_owned(),
                        message: format!("tmux send-keys failed: {}", err.trim()),
                    });
                }
                Ok(())
            }
        })
        .await
    }

    /// Bridges a large payload through a scope-private temp file via
    /// `load-buffer` + `paste-buffer -d`, bypassing the TTY input path so
    /// arbitrarily long scripts arrive byte-exact.
    async fn paste_buffer(&self, id: &str, keys: &str) -> ToolsResult<()> {
        let bridge = stage_bridge_file(&self.scope_root, id, keys.as_bytes())?;
        let path_str = bridge.path().to_string_lossy().into_owned();
        let empty_env = BTreeMap::new();
        let result = async {
            let (code, _o, err) = self.run(&["load-buffer", &path_str], &empty_env).await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("tmux load-buffer failed (exit {code}): {}", err.trim()),
                });
            }
            let (code, _o, err) = self
                .run(&["paste-buffer", "-d", "-t", id], &empty_env)
                .await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: "mux_session".to_owned(),
                    message: format!("tmux paste-buffer failed (exit {code}): {}", err.trim()),
                });
            }
            Ok(())
        }
        .await;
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
        let start_arg = format!("-{lines}");
        let empty_env = BTreeMap::new();
        let (code, stdout, err) = self
            .run(&["capture-pane", "-p", "-J", "-t", id, "-S", &start_arg], &empty_env)
            .await?;
        if code != 0 {
            return Err(ToolError::NotFound {
                tool: "mux_session".to_owned(),
                target: format!("{id} ({})", err.trim()),
            });
        }
        Ok(trim_pane_viewport_tail(&stdout, lines))
    }

    pub(super) async fn list_sessions(
        &self,
        owner_session: Option<&str>,
    ) -> ToolsResult<Vec<MuxSessionInfo>> {
        let empty_env = BTreeMap::new();
        let (code, stdout, stderr) = self
            .run(
                &[
                    "list-sessions",
                    "-F",
                    "#{session_name}\t#{pane_dead}\t#{pane_current_command}",
                ],
                &empty_env,
            )
            .await?;
        let mut tracked = self.sessions.lock().await;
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
                if owner_matches(entry.owner_session.as_deref(), owner_session) {
                    result.push(entry.info.clone());
                }
            } else if owner_session.is_none() {
                result.push(MuxSessionInfo {
                    id: name.to_owned(),
                    backend: MuxBackendKind::Tmux,
                    command: cur_cmd.to_owned(),
                    cwd: PathBuf::new(),
                    alive: !pane_dead,
                    socket_path: Some(self.socket_path.clone()),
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
        let empty_env = BTreeMap::new();
        let _ = self.run(&["kill-session", "-t", id], &empty_env).await;
        if sessions.is_empty() {
            let _ = self.run(&["kill-server"], &empty_env).await;
            self.cleanup_socket_files();
        }
        Ok(())
    }

    pub(super) async fn cleanup_all(&self) -> ToolsResult<()> {
        let ids: Vec<String> = {
            let mut sessions = self.sessions.lock().await;
            std::mem::take(&mut *sessions).into_keys().collect()
        };
        let empty_env = BTreeMap::new();
        for id in ids {
            let _ = self.run(&["kill-session", "-t", &id], &empty_env).await;
        }
        let _ = self.run(&["kill-server"], &empty_env).await;
        self.cleanup_socket_files();
        Ok(())
    }

    pub(super) fn cleanup_socket_files(&self) {
        let _ = std::fs::remove_file(&self.socket_path);
        if let Some(dir) = &self.owned_socket_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Synchronous last-resort teardown for `Drop`.
    pub(super) fn force_kill_server(&self) {
        if !self.socket_path.exists() {
            self.cleanup_socket_files();
            return;
        }
        let _ = std::process::Command::new(&self.config.tmux_binary)
            .arg("-f")
            .arg("/dev/null")
            .arg("-S")
            .arg(&self.socket_path)
            .arg("kill-server")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        self.cleanup_socket_files();
    }
}

/// Strips empty trailing viewport padding rows emitted by `tmux capture-pane` before
/// slicing `lines`, while preserving any trailing `Pane is dead (...)` footer right
/// below the last non-empty output line so fast-crash diagnostics are never hidden
/// behind blank terminal rows.
pub(super) fn trim_pane_viewport_tail(raw: &str, lines: usize) -> String {
    let trimmed = raw.trim_end_matches('\n');
    if trimmed.is_empty() {
        return String::new();
    }
    let mut all_lines: Vec<&str> = trimmed.split('\n').collect();
    while all_lines.len() > 1 && all_lines.last().is_some_and(|l| l.trim().is_empty()) {
        all_lines.pop();
    }
    let dead_footer = if all_lines
        .last()
        .is_some_and(|l| l.trim_start().starts_with("Pane is dead"))
    {
        all_lines.pop()
    } else {
        None
    };
    while all_lines.last().is_some_and(|l| l.trim().is_empty()) {
        all_lines.pop();
    }
    if let Some(footer) = dead_footer {
        all_lines.push(footer);
    }
    let start = all_lines.len().saturating_sub(lines);
    all_lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::trim_pane_viewport_tail;

    #[test]
    fn trim_pane_viewport_tail_preserves_error_above_dead_footer() {
        let mut raw = String::from("ssh: Permission denied (publickey).\nConnection closed.\n");
        for _ in 0..35 {
            raw.push('\n');
        }
        raw.push_str("Pane is dead (status 255, Sat Dec 26 16:46:32 2026)\n");
        let captured = trim_pane_viewport_tail(&raw, 10);
        assert!(captured.contains("Permission denied (publickey)"), "got: {captured}");
        assert!(captured.contains("Pane is dead (status 255"), "got: {captured}");
        assert_eq!(captured.lines().count(), 3);
    }
}
