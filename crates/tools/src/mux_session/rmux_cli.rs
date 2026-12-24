//! CLI transport for the `rmux` backend: drives the host `rmux` binary
//! directly (tmux-style command surface) with `RMUX_DISABLE_TMUX_FALLBACK=1`
//! pinned so it never silently re-enters tmux behind our routing decisions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command as TokioCommand;

use crate::error::{ToolError, ToolsResult};

use super::chunked_io::{CHUNK_TARGET_BYTES, CHUNK_YIELD_MS, needs_bridge, stage_bridge_file, write_chunked};
use super::MuxSendMode;

/// Env pin that keeps a CLI-driven `rmux` from falling back to tmux behind
/// our back (`tmux` is its own backend selection, not a hidden transport).
pub(super) const RMUX_NO_TMUX_FALLBACK: &str = "RMUX_DISABLE_TMUX_FALLBACK";

const TOOL: &str = "mux_session";

pub(super) struct RmuxCliRunner {
    binary: PathBuf,
    socket: Option<PathBuf>,
    timeout_ms: u64,
}

impl RmuxCliRunner {
    pub(super) fn new(binary: PathBuf, socket: Option<PathBuf>, timeout_ms: u64) -> Self {
        Self { binary, socket, timeout_ms }
    }

    pub(super) async fn run(
        &self,
        args: &[&str],
        env: &BTreeMap<String, String>,
    ) -> ToolsResult<(i32, String, String)> {
        let mut cmd = TokioCommand::new(&self.binary);
        if let Some(sock) = &self.socket {
            cmd.arg("-S").arg(sock);
        }
        cmd.args(args);
        for (k, _) in std::env::vars() {
            if qioqio_sandbox::should_strip_secret_env_key(&k) {
                cmd.env_remove(&k);
            }
        }
        cmd.env(RMUX_NO_TMUX_FALLBACK, "1");
        for (k, v) in env {
            if !qioqio_sandbox::should_strip_secret_env_key(k) {
                cmd.env(k, v);
            }
        }
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.kill_on_drop(true);

        let timeout = Duration::from_millis(self.timeout_ms);
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| ToolError::Timeout {
                tool: TOOL.to_owned(),
                timeout_ms: self.timeout_ms,
            })??;
        let code = output.status.code().unwrap_or(-1);
        Ok((
            code,
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }

    /// Literal input through `send-keys -l` in UTF-8 aligned `<= 512`-byte
    /// chunks with `2 ms` yields; large payloads bridge via temp file.
    pub(super) async fn send_input(
        &self,
        scope_root: &Path,
        id: &str,
        keys: &str,
        mode: MuxSendMode,
    ) -> ToolsResult<()> {
        if needs_bridge(keys.len(), mode == MuxSendMode::PasteBuffer) {
            self.paste_bridge(scope_root, id, keys).await
        } else {
            self.chunked(id, keys).await
        }
    }

    async fn chunked(&self, id: &'_ str, keys: &'_ str) -> ToolsResult<()> {
        write_chunked(keys.as_bytes(), CHUNK_TARGET_BYTES, CHUNK_YIELD_MS, |chunk| {
            let text = String::from_utf8_lossy(chunk).into_owned();
            async move {
                let empty = BTreeMap::new();
                let (code, _o, err) = self
                    .run(&["send-keys", "-l", "-t", id, "--", &text], &empty)
                    .await?;
                if code != 0 {
                    return Err(ToolError::InvalidInput {
                        tool: TOOL.to_owned(),
                        message: format!("rmux send-keys failed: {}", err.trim()),
                    });
                }
                Ok(())
            }
        })
        .await
    }

    /// Large payloads stage into a scope-private temp file and inject through
    /// `load-buffer` + `paste-buffer -d`, bypassing the TTY input path.
    pub(super) async fn paste_bridge(
        &self,
        scope_root: &Path,
        id: &str,
        keys: &str,
    ) -> ToolsResult<()> {
        let bridge = stage_bridge_file(scope_root, id, keys.as_bytes())?;
        let path_str = bridge.path().to_string_lossy().into_owned();
        let empty = BTreeMap::new();
        let result = async {
            let (code, _o, err) = self.run(&["load-buffer", &path_str], &empty).await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: TOOL.to_owned(),
                    message: format!("rmux load-buffer failed (exit {code}): {}", err.trim()),
                });
            }
            let (code, _o, err) = self.run(&["paste-buffer", "-d", "-t", id], &empty).await?;
            if code != 0 {
                return Err(ToolError::InvalidInput {
                    tool: TOOL.to_owned(),
                    message: format!("rmux paste-buffer failed (exit {code}): {}", err.trim()),
                });
            }
            Ok(())
        }
        .await;
        drop(bridge); // 用完即删：remove the staged file immediately.
        result
    }
}
