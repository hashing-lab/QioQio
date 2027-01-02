//! Built-in pure-Rust fallback mux backed by `rightkit-pty` (piped stdio as a
//! last resort). Besides the raw scrolling ring buffer every PTY session also
//! feeds a `vt100::Parser` screen emulator, so `capture_pane` renders clean,
//! readable plain-text terminal frames (carriage-return progress bars,
//! backspaces, cursor movement) even without a host multiplexer.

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

use super::chunked_io::{CHUNK_TARGET_BYTES, CHUNK_YIELD_MS, write_chunked};
use super::{MuxBackendKind, MuxConfig, MuxSendMode, MuxSessionInfo, now_ms};

pub(super) struct RingOutputBuffer {
    bytes: VecDeque<u8>,
    max_bytes: usize,
    overflowed: bool,
}

impl RingOutputBuffer {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            max_bytes: max_bytes.max(1024),
            overflowed: false,
        }
    }

    pub(super) fn push_chunk(&mut self, chunk: &[u8]) {
        if chunk.len() >= self.max_bytes {
            if !self.bytes.is_empty() || chunk.len() > self.max_bytes {
                self.overflowed = true;
            }
            self.bytes.clear();
            let start = chunk.len() - self.max_bytes;
            self.bytes.extend(&chunk[start..]);
            return;
        }
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(self.max_bytes);
        if overflow > 0 {
            self.overflowed = true;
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

    pub(super) fn raw_text_capped(&self, max_bytes: usize) -> (String, bool) {
        if self.bytes.is_empty() {
            return (String::new(), self.overflowed);
        }
        if self.overflowed {
            return self.raw_text_tail_capped(max_bytes);
        }
        let raw_vec: Vec<u8> = self.bytes.iter().copied().collect();
        let truncated = raw_vec.len() > max_bytes;
        let slice = if truncated {
            let mut end = max_bytes;
            while end > 0 && std::str::from_utf8(&raw_vec[..end]).is_err() {
                if max_bytes - end >= 4 {
                    break;
                }
                end -= 1;
            }
            &raw_vec[..end]
        } else {
            &raw_vec[..]
        };
        (String::from_utf8_lossy(slice).into_owned(), truncated)
    }

    /// Returns the trailing `max_bytes` slice aligned to a valid UTF-8 character boundary.
    /// Used for auto-detach `initial_output` and overflowed ring buffers so recent prompts
    /// and error tails are never hidden behind startup banners or middle slices.
    pub(super) fn raw_text_tail_capped(&self, max_bytes: usize) -> (String, bool) {
        if self.bytes.is_empty() {
            return (String::new(), self.overflowed);
        }
        let raw_vec: Vec<u8> = self.bytes.iter().copied().collect();
        let truncated = self.overflowed || raw_vec.len() > max_bytes;
        let slice = if raw_vec.len() > max_bytes {
            let mut start = raw_vec.len() - max_bytes;
            let limit = (start + 4).min(raw_vec.len());
            while start < limit && (raw_vec[start] & 0b1100_0000) == 0b1000_0000 {
                start += 1;
            }
            &raw_vec[start..]
        } else {
            &raw_vec[..]
        };
        (String::from_utf8_lossy(slice).into_owned(), truncated)
    }
}

/// Combined output state fed by the reader task: the raw ring buffer for deep
/// scrollback plus the `vt100` screen emulation for clean visible frames.
pub(super) struct BuiltinOutput {
    ring: RingOutputBuffer,
    screen: Option<vt100::Parser>,
    screen_rows: u16,
}

impl BuiltinOutput {
    pub(super) fn new(max_bytes: usize, rows: u16, cols: u16) -> Self {
        Self {
            ring: RingOutputBuffer::new(max_bytes),
            screen: Some(vt100::Parser::new(rows, cols, 0)),
            screen_rows: rows.max(1),
        }
    }

    pub(super) fn pipe(max_bytes: usize) -> Self {
        // Piped-stdio sessions have no terminal emulation to honour.
        Self {
            ring: RingOutputBuffer::new(max_bytes),
            screen: None,
            screen_rows: 0,
        }
    }

    pub(super) fn push_chunk(&mut self, chunk: &[u8]) {
        self.ring.push_chunk(chunk);
        if let Some(parser) = self.screen.as_mut() {
            parser.process(chunk);
        }
    }

    /// Clean terminal snapshot: within the visible screen the emulated grid
    /// resolves `\r` overwrites, backspaces and cursor motion; deeper
    /// histories fall back to the raw ring buffer.
    pub(super) fn capture(&self, lines: usize) -> String {
        if let Some(parser) = self.screen.as_ref()
            && lines <= usize::from(self.screen_rows)
        {
            let text = parser.screen().contents();
            let mut rows: Vec<&str> =
                text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
            if rows.last().is_some_and(|l| l.is_empty()) {
                rows.pop();
            }
            let start = rows.len().saturating_sub(lines);
            return rows[start..].join("\n");
        }
        self.ring.tail_lines(lines)
    }

    pub(super) fn raw_text_capped(&self, max_bytes: usize) -> (String, bool) {
        self.ring.raw_text_capped(max_bytes)
    }

    pub(super) fn raw_text_tail_capped(&self, max_bytes: usize) -> (String, bool) {
        self.ring.raw_text_tail_capped(max_bytes)
    }

    pub(super) fn last_non_empty_line(&self, max_chars: usize) -> String {
        // Prefer the `vt100` screen's last non-empty visible row so `\r` progress bars
        // (`ffuf`, `curl -#`, `gobuster`, `tqdm`) and ANSI-colored prompts report the latest
        // live frame cleanly instead of getting stuck on frame 1 or raw escape bytes.
        let screen_line = self.screen.as_ref().and_then(|parser| {
            let contents = parser.screen().contents();
            contents
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_owned)
        });
        let raw_line = screen_line.unwrap_or_else(|| {
            let text = self.ring.tail_lines(20);
            text.lines()
                .rev()
                .map(|l| l.rsplit('\r').find(|seg| !seg.trim().is_empty()).unwrap_or(l).trim())
                .find(|l| !l.is_empty())
                .unwrap_or("")
                .to_owned()
        });
        if raw_line.chars().count() <= max_chars {
            raw_line
        } else {
            let kept: String = raw_line.chars().take(max_chars.saturating_sub(3)).collect();
            format!("{kept}...")
        }
    }
}

#[cfg(unix)]
pub(crate) fn kill_unix_process_group(pid: u32) {
    if pid <= 1 {
        return;
    }
    let _ = std::process::Command::new("kill")
        .args(["-9", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
pub(crate) fn kill_unix_process_group(_pid: u32) {}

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
    pub(super) output: Arc<StdMutex<BuiltinOutput>>,
    pub(super) writer: Option<BuiltinWriter>,
    pub(super) process: BuiltinProcess,
    pub(super) child_pgid: Option<u32>,
    pub(super) reader_tasks: Vec<JoinHandle<()>>,
    pub(super) is_pty: bool,
    pub(super) exit_code: Option<i32>,
    pub(super) finished_at_ms: Option<u64>,
    pub(super) max_wall_secs: Option<u64>,
    pub(super) is_auto_background: bool,
    pub(super) done_notified: bool,
    pub(super) last_projected_tail: Option<String>,
    pub(super) last_projected_at_ms: u64,
    pub(super) owner_session: Option<String>,
}

pub(super) struct ReapedBuiltinHandles {
    process: Option<BuiltinProcess>,
    reader_tasks: Vec<JoinHandle<()>>,
}

impl ReapedBuiltinHandles {
    pub(super) async fn teardown(self) {
        for task in self.reader_tasks {
            task.abort();
        }
        match self.process {
            Some(BuiltinProcess::Pty(child_lock)) => {
                let taken = child_lock.lock().ok().and_then(|mut g| g.take());
                if let Some(mut child) = taken {
                    let pid = child.id();
                    let _ = child.cancel(Default::default()).await;
                    kill_unix_process_group(pid);
                }
            }
            Some(BuiltinProcess::Pipe(child_lock)) => {
                let mut guard = child_lock.lock().await;
                if let Some(mut child) = guard.take() {
                    if let Some(pid) = child.id() {
                        kill_unix_process_group(pid);
                    }
                    let _ = child.kill().await;
                }
            }
            None => {}
        }
    }
}

impl Drop for BuiltinSession {
    fn drop(&mut self) {
        self.info.alive = false;
        self.writer = None;
        for task in self.reader_tasks.drain(..) {
            task.abort();
        }
        match &self.process {
            BuiltinProcess::Pty(child_lock) => {
                if let Ok(mut guard) = child_lock.try_lock()
                    && let Some(child) = guard.take()
                {
                    kill_unix_process_group(child.id());
                } else if let Some(pgid) = self.child_pgid {
                    kill_unix_process_group(pgid);
                }
            }
            BuiltinProcess::Pipe(child_lock) => {
                if let Ok(mut guard) = child_lock.try_lock()
                    && let Some(child) = guard.as_mut()
                {
                    if let Some(pid) = child.id() {
                        kill_unix_process_group(pid);
                    }
                    let _ = child.start_kill();
                } else if let Some(pgid) = self.child_pgid {
                    kill_unix_process_group(pgid);
                }
            }
        }
    }
}

impl BuiltinSession {
    pub(super) fn process_pid(&self) -> Option<u32> {
        match &self.process {
            BuiltinProcess::Pty(child_lock) => child_lock
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().map(PtyChild::id)),
            BuiltinProcess::Pipe(child_lock) => child_lock
                .try_lock()
                .ok()
                .and_then(|guard| guard.as_ref().and_then(TokioChild::id)),
        }
    }

    pub(super) fn detach_handles_for_reap(&mut self) -> ReapedBuiltinHandles {
        self.info.alive = false;
        self.writer = None;
        let reader_tasks = std::mem::take(&mut self.reader_tasks);
        let process = match &self.process {
            BuiltinProcess::Pty(child_lock) => {
                let taken = child_lock.lock().ok().and_then(|mut g| g.take());
                taken.map(|c| BuiltinProcess::Pty(Arc::new(StdMutex::new(Some(c)))))
            }
            BuiltinProcess::Pipe(child_lock) => Some(BuiltinProcess::Pipe(Arc::clone(child_lock))),
        };
        ReapedBuiltinHandles {
            process,
            reader_tasks,
        }
    }

    pub(super) fn check_alive(&mut self) -> bool {
        if !self.info.alive {
            return false;
        }
        match &self.process {
            BuiltinProcess::Pty(child_lock) => {
                if let Ok(mut guard) = child_lock.lock()
                    && let Some(child) = guard.as_mut()
                    && let Ok(Some(status)) = child.try_wait()
                {
                    let _ = guard.take();
                    self.info.alive = false;
                    self.writer = None;
                    self.exit_code = status.code().or(Some(0));
                    self.finished_at_ms = Some(now_ms());
                }
            }
            BuiltinProcess::Pipe(child_lock) => {
                if let Ok(mut guard) = child_lock.try_lock()
                    && let Some(child) = guard.as_mut()
                    && let Ok(Some(status)) = child.try_wait()
                {
                    let _ = guard.take();
                    self.info.alive = false;
                    self.writer = None;
                    self.exit_code = status.code().or(Some(0));
                    self.finished_at_ms = Some(now_ms());
                }
            }
        }
        self.info.alive
    }

    pub(super) async fn kill(&mut self) {
        self.info.alive = false;
        self.writer = None;
        for task in self.reader_tasks.drain(..) {
            task.abort();
        }
        match &self.process {
            BuiltinProcess::Pty(child_lock) => {
                let taken = child_lock.lock().ok().and_then(|mut g| g.take());
                if taken.is_none()
                    && let Some(pgid) = self.child_pgid
                {
                    kill_unix_process_group(pgid);
                }
                if let Some(mut child) = taken {
                    let pid = child.id();
                    let _ = child.cancel(Default::default()).await;
                    kill_unix_process_group(pid);
                }
            }
            BuiltinProcess::Pipe(child_lock) => {
                let mut guard = child_lock.lock().await;
                if let Some(mut child) = guard.take() {
                    if let Some(pid) = child.id() {
                        kill_unix_process_group(pid);
                    }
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
    spawn_builtin_shell_session(id, command, cwd, env, config, false)
}

pub(super) fn spawn_builtin_shell_session(
    id: &str,
    command: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    config: &MuxConfig,
    use_bash: bool,
) -> ToolsResult<BuiltinSession> {
    let output = Arc::new(StdMutex::new(BuiltinOutput::new(
        config.max_buffer_bytes,
        config.default_rows,
        config.default_cols,
    )));
    let (shell_prog, shell_flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else if use_bash {
        ("bash", "-c")
    } else {
        ("sh", "-c")
    };

    let mut pty_cmd = PtyCommand::new(shell_prog);
    pty_cmd.arg(shell_flag).arg(command);
    pty_cmd.current_dir(cwd);
    pty_cmd.size(PtySize::new(config.default_rows, config.default_cols));
    for (k, _) in std::env::vars() {
        if super::background_jobs::should_strip_secret_env_key(&k) {
            pty_cmd.env_remove(&k);
        }
    }
    for (k, v) in env {
        if !super::background_jobs::should_strip_secret_env_key(k) {
            pty_cmd.env(k, v);
        }
    }

    let (writer, process, reader_tasks, is_pty) = match pty_cmd.spawn() {
        Ok(mut child) => {
            let mut reader = child
                .take_reader()?
                .ok_or_else(|| ToolError::Sandbox("PTY reader already taken".to_owned()))?;
            let writer = child
                .take_writer()?
                .ok_or_else(|| ToolError::Sandbox("PTY writer already taken".to_owned()))?;
            let out_clone = Arc::clone(&output);
            let reader_task = tokio::spawn(async move {
                let mut tmp = [0u8; 4096];
                loop {
                    match reader.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = out_clone.lock() {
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
            *output.lock().map_err(|_| ToolError::Sandbox("output lock poisoned".to_owned()))? =
                BuiltinOutput::pipe(config.max_buffer_bytes);
            let mut cmd = TokioCommand::new(shell_prog);
            cmd.arg(shell_flag)
                .arg(command)
                .current_dir(cwd);
            for (k, _) in std::env::vars() {
                if super::background_jobs::should_strip_secret_env_key(&k) {
                    cmd.env_remove(&k);
                }
            }
            for (k, v) in env {
                if !super::background_jobs::should_strip_secret_env_key(k) {
                    cmd.env(k, v);
                }
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(unix)]
            cmd.process_group(0);
            let mut child = cmd.spawn()?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| ToolError::Sandbox("piped stdin unavailable".to_owned()))?;
            let mut tasks = Vec::new();
            if let Some(mut out) = child.stdout.take() {
                let out_clone = Arc::clone(&output);
                tasks.push(tokio::spawn(async move {
                    let mut tmp = [0u8; 4096];
                    while let Ok(n) = out.read(&mut tmp).await {
                        if n == 0 {
                            break;
                        }
                        if let Ok(mut guard) = out_clone.lock() {
                            guard.push_chunk(&tmp[..n]);
                        }
                    }
                }));
            }
            if let Some(mut err_stream) = child.stderr.take() {
                let out_clone = Arc::clone(&output);
                tasks.push(tokio::spawn(async move {
                    let mut tmp = [0u8; 4096];
                    while let Ok(n) = err_stream.read(&mut tmp).await {
                        if n == 0 {
                            break;
                        }
                        if let Ok(mut guard) = out_clone.lock() {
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
        backend: MuxBackendKind::Builtin,
        command: command.to_owned(),
        cwd: cwd.to_path_buf(),
        alive: true,
        socket_path: None,
        created_at_ms: now_ms(),
    };

    let child_pgid = match &process {
        BuiltinProcess::Pty(child_lock) => child_lock
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(PtyChild::id)),
        BuiltinProcess::Pipe(child_lock) => child_lock
            .try_lock()
            .ok()
            .and_then(|guard| guard.as_ref().and_then(TokioChild::id)),
    };

    Ok(BuiltinSession {
        info,
        output,
        writer: Some(writer),
        process,
        child_pgid,
        reader_tasks,
        is_pty,
        exit_code: None,
        finished_at_ms: None,
        max_wall_secs: None,
        is_auto_background: false,
        done_notified: false,
        last_projected_tail: None,
        last_projected_at_ms: 0,
        owner_session: None,
    })
}

/// Writes `keys` through the PTY/pipe writer in UTF-8 aligned
/// `<= CHUNK_TARGET_BYTES` slices with flushes and `2 ms` yields between
/// them, defeating the kernel `ICANON` 4096 B / 1024 B line truncation for
/// arbitrarily long single-line input.
pub(super) async fn write_builtin_keys(
    writer: BuiltinWriter,
    is_pty: bool,
    keys: &str,
    enter: bool,
    _mode: MuxSendMode,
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
            write_chunked(&payload, CHUNK_TARGET_BYTES, CHUNK_YIELD_MS, |chunk| {
                let w = Arc::clone(&w);
                let chunk = chunk.to_vec();
                async move {
                    let mut guard = w.lock().await;
                    guard.write_input(&chunk).await?;
                    Ok(())
                }
            })
            .await?;
        }
        BuiltinWriter::Pipe(w) => {
            write_chunked(&payload, CHUNK_TARGET_BYTES, CHUNK_YIELD_MS, |chunk| {
                let w = Arc::clone(&w);
                let chunk = chunk.to_vec();
                async move {
                    let mut guard = w.lock().await;
                    guard.write_all(&chunk).await?;
                    guard.flush().await?;
                    Ok(())
                }
            })
            .await?;
        }
    }
    Ok(())
}
