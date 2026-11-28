use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};

use rightkit_pty::{PtyChild, PtyCommand, PtySize, PtyWriter};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child as TokioChild, ChildStdin, Command as TokioCommand};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;

use crate::error::{ToolError, ToolsResult};

use super::{MuxBackendKind, MuxConfig, MuxSessionInfo, now_ms};

pub(super) struct RingOutputBuffer {
    bytes: VecDeque<u8>,
    max_bytes: usize,
}

impl RingOutputBuffer {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            max_bytes: max_bytes.max(1024),
        }
    }

    pub(super) fn push_chunk(&mut self, chunk: &[u8]) {
        if chunk.len() >= self.max_bytes {
            self.bytes.clear();
            let start = chunk.len() - self.max_bytes;
            self.bytes.extend(&chunk[start..]);
            return;
        }
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(self.max_bytes);
        if overflow > 0 {
            self.bytes.drain(0..overflow);
        }
        self.bytes.extend(chunk);
    }

    pub(super) fn tail_lines(&self, limit: usize) -> String {
        if self.bytes.is_empty() {
            return String::new();
        }
        let raw_vec: Vec<u8> = self.bytes.iter().copied().collect();
        let text = String::from_utf8_lossy(&raw_vec).replace("\r\n", "\n");
        let mut lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
        if lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        let start = lines.len().saturating_sub(limit);
        lines[start..].join("\n")
    }
}

pub(super) enum BuiltinWriter {
    Pty(Arc<AsyncMutex<PtyWriter>>),
    Pipe(Arc<AsyncMutex<ChildStdin>>),
}

pub(super) enum BuiltinProcess {
    Pty(Arc<StdMutex<Option<PtyChild>>>),
    Pipe(Arc<AsyncMutex<Option<TokioChild>>>),
}

pub(super) struct BuiltinSession {
    pub(super) info: MuxSessionInfo,
    pub(super) buffer: Arc<StdMutex<RingOutputBuffer>>,
    pub(super) writer: BuiltinWriter,
    pub(super) process: BuiltinProcess,
    pub(super) reader_tasks: Vec<JoinHandle<()>>,
    pub(super) is_pty: bool,
}

impl BuiltinSession {
    pub(super) fn check_alive(&mut self) -> bool {
        if !self.info.alive {
            return false;
        }
        match &self.process {
            BuiltinProcess::Pty(child_lock) => {
                if let Ok(mut guard) = child_lock.lock()
                    && let Some(child) = guard.as_mut()
                    && let Ok(Some(_)) = child.try_wait()
                {
                    self.info.alive = false;
                }
            }
            BuiltinProcess::Pipe(child_lock) => {
                if let Ok(mut guard) = child_lock.try_lock()
                    && let Some(child) = guard.as_mut()
                    && let Ok(Some(_)) = child.try_wait()
                {
                    self.info.alive = false;
                }
            }
        }
        self.info.alive
    }

    pub(super) async fn kill(&mut self) {
        self.info.alive = false;
        for task in self.reader_tasks.drain(..) {
            task.abort();
        }
        match &self.process {
            BuiltinProcess::Pty(child_lock) => {
                let taken = child_lock.lock().ok().and_then(|mut g| g.take());
                if let Some(child) = taken {
                    let _ = tokio::task::spawn_blocking(move || drop(child)).await;
                }
            }
            BuiltinProcess::Pipe(child_lock) => {
                let mut guard = child_lock.lock().await;
                if let Some(mut child) = guard.take() {
                    let _ = child.kill().await;
                }
            }
        }
    }
}

pub(super) fn spawn_builtin_session(
    id: &str,
    command: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    config: &MuxConfig,
) -> ToolsResult<BuiltinSession> {
    let buffer = Arc::new(StdMutex::new(RingOutputBuffer::new(config.max_buffer_bytes)));
    let (shell_prog, shell_flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };

    let mut pty_cmd = PtyCommand::new(shell_prog);
    pty_cmd.arg(shell_flag).arg(command);
    pty_cmd.current_dir(cwd);
    pty_cmd.size(PtySize::new(config.default_rows, config.default_cols));
    for (k, v) in env {
        pty_cmd.env(k, v);
    }

    let (writer, process, reader_tasks, is_pty) = match pty_cmd.spawn() {
        Ok(mut child) => {
            let mut reader = child
                .take_reader()?
                .ok_or_else(|| ToolError::Sandbox("PTY reader already taken".to_owned()))?;
            let writer = child
                .take_writer()?
                .ok_or_else(|| ToolError::Sandbox("PTY writer already taken".to_owned()))?;
            let buf_clone = Arc::clone(&buffer);
            let reader_task = tokio::spawn(async move {
                let mut tmp = [0u8; 4096];
                loop {
                    match reader.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = buf_clone.lock() {
                                guard.push_chunk(&tmp[..n]);
                            }
                        }
                    }
                }
            });
            (
                BuiltinWriter::Pty(Arc::new(AsyncMutex::new(writer))),
                BuiltinProcess::Pty(Arc::new(StdMutex::new(Some(child)))),
                vec![reader_task],
                true,
            )
        }
        Err(pty_err) => {
            tracing::debug!(
                error = %pty_err,
                "PTY allocation unavailable; falling back to piped stdio process"
            );
            let mut cmd = TokioCommand::new(shell_prog);
            cmd.arg(shell_flag)
                .arg(command)
                .current_dir(cwd)
                .envs(env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let mut child = cmd.spawn()?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| ToolError::Sandbox("piped stdin unavailable".to_owned()))?;
            let mut tasks = Vec::new();
            if let Some(mut out) = child.stdout.take() {
                let buf_clone = Arc::clone(&buffer);
                tasks.push(tokio::spawn(async move {
                    let mut tmp = [0u8; 4096];
                    while let Ok(n) = out.read(&mut tmp).await {
                        if n == 0 {
                            break;
                        }
                        if let Ok(mut guard) = buf_clone.lock() {
                            guard.push_chunk(&tmp[..n]);
                        }
                    }
                }));
            }
            if let Some(mut err) = child.stderr.take() {
                let buf_clone = Arc::clone(&buffer);
                tasks.push(tokio::spawn(async move {
                    let mut tmp = [0u8; 4096];
                    while let Ok(n) = err.read(&mut tmp).await {
                        if n == 0 {
                            break;
                        }
                        if let Ok(mut guard) = buf_clone.lock() {
                            guard.push_chunk(&tmp[..n]);
                        }
                    }
                }));
            }
            (
                BuiltinWriter::Pipe(Arc::new(AsyncMutex::new(stdin))),
                BuiltinProcess::Pipe(Arc::new(AsyncMutex::new(Some(child)))),
                tasks,
                false,
            )
        }
    };

    let info = MuxSessionInfo {
        id: id.to_owned(),
        backend: MuxBackendKind::BuiltinMux,
        command: command.to_owned(),
        cwd: cwd.to_path_buf(),
        alive: true,
        socket_path: None,
        created_at_ms: now_ms(),
    };

    Ok(BuiltinSession {
        info,
        buffer,
        writer,
        process,
        reader_tasks,
        is_pty,
    })
}

pub(super) async fn write_builtin_keys(
    writer: BuiltinWriter,
    is_pty: bool,
    keys: &str,
    enter: bool,
) -> ToolsResult<()> {
    let mut payload = Vec::with_capacity(keys.len() + 2);
    match keys {
        "C-c" | "^C" => payload.push(0x03),
        "C-d" | "^D" => payload.push(0x04),
        _ => payload.extend_from_slice(keys.as_bytes()),
    }
    if enter {
        payload.push(if is_pty { b'\r' } else { b'\n' });
    }
    match writer {
        BuiltinWriter::Pty(w) => {
            let mut guard = w.lock().await;
            guard.write_input(&payload).await?;
        }
        BuiltinWriter::Pipe(w) => {
            let mut guard = w.lock().await;
            guard.write_all(&payload).await?;
            guard.flush().await?;
        }
    }
    Ok(())
}
