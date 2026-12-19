//! Controlled host PTY session manager backing Wave 4 Admin-only E2EE Web Terminal.
//!
//! Security & resource invariants:
//! - Always spawns inside the thread's canonical resolved local working directory (`workdir`).
//! - Bounded concurrency (max 4 concurrent PTYs across the host) and 30-minute idle auto-close.
//! - Cleanly kills the child shell process on explicit `close()` or `Drop`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use qioqio_daemon::{DaemonError, DaemonResult, RemoteBridgeEvent};
use rightkit_pty::{PtyCommand, PtySize};
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

const MAX_HOST_PTYS: usize = 4;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

enum PtyCtrl {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Close,
}

struct PtyHandle {
    ctrl_tx: mpsc::UnboundedSender<PtyCtrl>,
}

/// Thread-safe registry of active remote admin PTY sessions owned by [`DesktopRemoteBridge`].
#[derive(Default)]
pub(super) struct RemotePtyRegistry {
    sessions: Arc<Mutex<HashMap<String, PtyHandle>>>,
}

impl Drop for RemotePtyRegistry {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.sessions.lock() {
            for (_, handle) in guard.drain() {
                let _ = handle.ctrl_tx.send(PtyCtrl::Close);
            }
        }
    }
}

fn resolve_shell() -> (String, String) {
    #[cfg(windows)]
    let path = std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".to_owned());
    #[cfg(not(windows))]
    let path = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty() && Path::new(s.trim()).exists())
        .unwrap_or_else(|| "/bin/bash".to_owned());
    let name = Path::new(&path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sh")
        .to_owned();
    (path, name)
}

impl RemotePtyRegistry {
    #[must_use]
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn open(
        &self,
        workdir: PathBuf,
        cols: u16,
        rows: u16,
        events_tx: broadcast::Sender<RemoteBridgeEvent>,
    ) -> DaemonResult<(String, String, String)> {
        if !workdir.is_dir() {
            return Err(DaemonError::InvalidTarget(format!(
                "thread workdir '{}' is not an accessible local directory",
                workdir.display()
            )));
        }
        let canon_cwd = std::fs::canonicalize(&workdir).unwrap_or(workdir);
        let cwd_str = canon_cwd.display().to_string();

        let term_id = format!("pty-{}", &Uuid::new_v4().to_string()[..8]);
        let (shell_path, shell_name) = resolve_shell();

        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<PtyCtrl>();
        {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| DaemonError::Backend("pty registry lock poisoned".to_owned()))?;
            if guard.len() >= MAX_HOST_PTYS {
                return Err(DaemonError::Backend(format!(
                    "host terminal limit ({MAX_HOST_PTYS}) reached; close an existing terminal first"
                )));
            }
            guard.insert(term_id.clone(), PtyHandle { ctrl_tx });
        }

        let sessions_arc = Arc::clone(&self.sessions);
        let tid_task = term_id.clone();
        let safe_cols = cols.clamp(20, 300);
        let safe_rows = rows.clamp(6, 120);

        tokio::spawn(async move {
            let mut cmd = PtyCommand::new(&shell_path);
            cmd.current_dir(&canon_cwd)
                .env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor")
                .env("CLICOLOR", "1")
                .size(PtySize::new(safe_rows, safe_cols));

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(err) => {
                    if let Ok(mut g) = sessions_arc.lock() {
                        g.remove(&tid_task);
                    }
                    let _ = events_tx.send(RemoteBridgeEvent::TerminalExited {
                        terminal_id: tid_task,
                        exit_code: None,
                        reason: format!("failed spawning shell: {err}"),
                    });
                    return;
                }
            };

            let Ok(Some(mut reader)) = child.take_reader() else {
                drop(child);
                if let Ok(mut g) = sessions_arc.lock() {
                    g.remove(&tid_task);
                }
                let _ = events_tx.send(RemoteBridgeEvent::TerminalExited {
                    terminal_id: tid_task,
                    exit_code: None,
                    reason: "PTY reader unavailable".to_owned(),
                });
                return;
            };
            let Ok(Some(mut writer)) = child.take_writer() else {
                drop(child);
                if let Ok(mut g) = sessions_arc.lock() {
                    g.remove(&tid_task);
                }
                let _ = events_tx.send(RemoteBridgeEvent::TerminalExited {
                    terminal_id: tid_task,
                    exit_code: None,
                    reason: "PTY writer unavailable".to_owned(),
                });
                return;
            };

            let tx_out = events_tx.clone();
            let tid_read = tid_task.clone();
            let mut read_task = tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let _ = tx_out.send(RemoteBridgeEvent::TerminalOutput {
                        terminal_id: tid_read.clone(),
                        data: chunk,
                    });
                }
            });

            let idle_deadline = tokio::time::sleep(IDLE_TIMEOUT);
            tokio::pin!(idle_deadline);
            let reason: String;
            let mut exit_code: Option<i32> = None;

            loop {
                tokio::select! {
                    _ = &mut idle_deadline => {
                        reason = "idle timeout (30m)".to_owned();
                        break;
                    }
                    ctrl = ctrl_rx.recv() => {
                        idle_deadline.as_mut().reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                        match ctrl {
                            Some(PtyCtrl::Input(bytes)) => {
                                if writer.write_input(&bytes).await.is_err() {
                                    reason = "pty write closed".to_owned();
                                    break;
                                }
                            }
                            Some(PtyCtrl::Resize { cols, rows }) => {
                                let _ = child.resize(PtySize::new(rows, cols));
                            }
                            Some(PtyCtrl::Close) | None => {
                                reason = "closed by remote peer".to_owned();
                                break;
                            }
                        }
                    }
                    _ = &mut read_task => {
                        exit_code = match child.try_wait() {
                            Ok(Some(st)) => st.code(),
                            _ => tokio::time::timeout(Duration::from_millis(200), child.wait())
                                .await
                                .ok()
                                .and_then(Result::ok)
                                .and_then(|st| st.code()),
                        };
                        reason = "shell exited".to_owned();
                        break;
                    }
                }
            }

            drop(writer);
            drop(child);
            read_task.abort();
            if let Ok(mut g) = sessions_arc.lock() {
                g.remove(&tid_task);
            }
            let _ = events_tx.send(RemoteBridgeEvent::TerminalExited {
                terminal_id: tid_task,
                exit_code,
                reason,
            });
        });

        Ok((term_id, cwd_str, shell_name))
    }

    pub(super) fn send_input(&self, terminal_id: &str, data: &str) -> DaemonResult<()> {
        let guard = self
            .sessions
            .lock()
            .map_err(|_| DaemonError::Backend("pty registry lock poisoned".to_owned()))?;
        let handle = guard
            .get(terminal_id)
            .ok_or_else(|| DaemonError::InvalidTarget(format!("terminal '{terminal_id}' not found")))?;
        handle
            .ctrl_tx
            .send(PtyCtrl::Input(data.as_bytes().to_vec()))
            .map_err(|_| DaemonError::Backend("terminal closed".to_owned()))
    }

    pub(super) fn resize(&self, terminal_id: &str, cols: u16, rows: u16) -> DaemonResult<()> {
        let guard = self
            .sessions
            .lock()
            .map_err(|_| DaemonError::Backend("pty registry lock poisoned".to_owned()))?;
        let handle = guard
            .get(terminal_id)
            .ok_or_else(|| DaemonError::InvalidTarget(format!("terminal '{terminal_id}' not found")))?;
        handle
            .ctrl_tx
            .send(PtyCtrl::Resize { cols, rows })
            .map_err(|_| DaemonError::Backend("terminal closed".to_owned()))
    }

    pub(super) fn close(&self, terminal_id: &str) {
        if let Ok(mut guard) = self.sessions.lock()
            && let Some(handle) = guard.remove(terminal_id)
        {
            let _ = handle.ctrl_tx.send(PtyCtrl::Close);
        }
    }
}
