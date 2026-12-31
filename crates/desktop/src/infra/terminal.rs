use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alacritty_terminal::Term;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags as CellFlags;
use alacritty_terminal::term::{Config as TermConfig, TermMode};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Processor};
use base64::Engine as _;
use rightkit_pty::{PtyCommand, PtySize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::infra::git::resolve_existing_dir;

/// Live lifecycle status of an [`EmbeddedTerminal`]'s OS PTY session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtyStatus {
    Idle,
    Running { shell: String },
    Exited { shell: String, code: Option<i32> },
    Failed { shell: String, error: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalViewportSnapshot {
    pub lines: Vec<TerminalRenderLine>,
    /// Cursor `(row_idx_in_lines, col)` when `SHOW_CURSOR` is enabled.
    pub cursor: Option<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalColor {
    DefaultFg,
    DefaultBg,
    Ansi(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalSpan {
    pub text: String,
    pub fg: TerminalColor,
    pub bg: TerminalColor,
    pub bold: bool,
    pub dim: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalRenderLine {
    pub row: usize,
    pub spans: Vec<TerminalSpan>,
}

/// Character grid coordinate inside a [`TerminalViewportSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalGridPos {
    pub row: usize,
    pub col: usize,
}

/// Interactive mouse text selection across terminal grid rows and columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor: TerminalGridPos,
    pub focus: TerminalGridPos,
    pub dragging: bool,
}

impl TerminalSelection {
    /// Returns `(start, end)` ordered chronologically by `(row, col)`.
    #[must_use]
    pub fn ordered(self) -> (TerminalGridPos, TerminalGridPos) {
        if (self.anchor.row, self.anchor.col) <= (self.focus.row, self.focus.col) {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.anchor == self.focus
    }

    /// Returns the selected character half-open range `[start_col, end_col)` on `row`.
    #[must_use]
    pub fn row_col_range(self, row: usize, line_char_len: usize) -> Option<(usize, usize)> {
        if self.is_empty() || line_char_len == 0 {
            return None;
        }
        let (start, end) = self.ordered();
        if row < start.row || row > end.row {
            return None;
        }
        let from = if row == start.row {
            start.col.min(line_char_len)
        } else {
            0
        };
        let to = if row == end.row {
            end.col.min(line_char_len)
        } else {
            line_char_len
        };
        (from < to).then_some((from, to))
    }
}

/// Concatenates styled spans of a terminal line into plain text.
#[must_use]
pub fn line_plain_text(line: &TerminalRenderLine) -> String {
    line.spans.iter().map(|s| s.text.as_str()).collect()
}

/// Extracts plain text covered by `sel` across single or multiple rows.
#[must_use]
pub fn extract_selection_text(lines: &[TerminalRenderLine], sel: TerminalSelection) -> String {
    if sel.is_empty() || lines.is_empty() {
        return String::new();
    }
    let (start, end) = sel.ordered();
    let first_row = start.row.min(lines.len().saturating_sub(1));
    let last_row = end.row.min(lines.len().saturating_sub(1));
    let mut out = Vec::with_capacity(last_row - first_row + 1);
    for (offset, line) in lines[first_row..=last_row].iter().enumerate() {
        let row = first_row + offset;
        let full = line_plain_text(line);
        let chars: Vec<char> = full.chars().collect();
        let from = if row == start.row {
            start.col.min(chars.len())
        } else {
            0
        };
        let to = if row == end.row {
            end.col.min(chars.len())
        } else {
            chars.len()
        };
        let slice: String = if from < to {
            chars[from..to].iter().collect()
        } else {
            String::new()
        };
        if row < end.row {
            out.push(slice.trim_end().to_owned());
        } else {
            out.push(slice);
        }
    }
    out.join("\n")
}

/// Returns `(start_col, end_col)` character bounds for double-click word selection.
#[must_use]
pub fn word_bounds_at(line_text: &str, col: usize) -> (usize, usize) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Class {
        Word,
        Space,
        Punct,
    }
    let classify = |c: char| {
        if c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':' | '~') {
            Class::Word
        } else if c.is_whitespace() {
            Class::Space
        } else {
            Class::Punct
        }
    };
    let chars: Vec<char> = line_text.chars().collect();
    if chars.is_empty() {
        return (0, 0);
    }
    let idx = col.min(chars.len().saturating_sub(1));
    let target = classify(chars[idx]);
    let mut start = idx;
    while start > 0 && classify(chars[start - 1]) == target {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < chars.len() && classify(chars[end]) == target {
        end += 1;
    }
    (start, end)
}

/// Returns `true` when terminal scroll offset is at (or within `16px` of) the bottom.
#[must_use]
pub fn is_scroll_at_bottom(max_y: f32, offset_y: f32) -> bool {
    max_y <= 1.0 || (max_y + offset_y).max(0.0) <= 16.0
}

/// Updates sticky terminal auto-scroll state on a mouse-wheel `ScrollWheelEvent`:
/// scrolling upward pauses auto-scroll; scrolling back down to the bottom resumes it.
#[must_use]
pub fn evaluate_terminal_scroll_wheel(
    currently_auto: bool,
    wheel_delta_y: f32,
    max_y: f32,
    offset_y: f32,
) -> bool {
    if max_y <= 1.0 {
        return true;
    }
    if wheel_delta_y > 0.5 {
        return false;
    }
    if wheel_delta_y < -0.5 {
        let next_off_y = (offset_y + wheel_delta_y).clamp(-max_y, 0.0);
        return is_scroll_at_bottom(max_y, offset_y) || is_scroll_at_bottom(max_y, next_off_y);
    }
    currently_auto
}

struct TermDims {
    columns: usize,
    screen_lines: usize,
}

impl Dimensions for TermDims {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }

    fn screen_lines(&self) -> usize {
        self.screen_lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

enum PtyControl {
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Shutdown,
}

/// Live handle to a persistent interactive shell running inside a real OS PTY (`rightkit-pty`).
struct PtySessionHandle {
    ctrl_tx: mpsc::UnboundedSender<PtyControl>,
    alive: Arc<AtomicBool>,
    shell_name: String,
    #[cfg(target_os = "linux")]
    shell_pid: Arc<AtomicU32>,
}

impl PtySessionHandle {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn send_input(&self, bytes: Vec<u8>) -> bool {
        self.is_alive() && self.ctrl_tx.send(PtyControl::Input(bytes)).is_ok()
    }

    fn send_resize(&self, cols: usize, rows: usize) {
        if self.is_alive() {
            let cols = cols.clamp(20, u16::MAX as usize) as u16;
            let rows = rows.clamp(4, u16::MAX as usize) as u16;
            let _ = self.ctrl_tx.send(PtyControl::Resize { cols, rows });
        }
    }
}

impl Drop for PtySessionHandle {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.ctrl_tx.send(PtyControl::Shutdown);
    }
}

/// Resolves the user's preferred interactive shell (`$SHELL`, falling back to zsh/bash/sh).
#[must_use]
pub fn resolve_interactive_shell() -> String {
    if let Ok(shell) = std::env::var("SHELL") {
        let trimmed = shell.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return trimmed.to_string();
        }
    }
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &["/bin/zsh", "/bin/bash", "/bin/sh"]
    } else {
        &["/bin/bash", "/bin/zsh", "/bin/sh"]
    };
    for path in candidates {
        if Path::new(path).is_file() {
            return (*path).to_string();
        }
    }
    "sh".to_string()
}

/// Returns the short executable name of the default interactive shell (e.g. `zsh`, `bash`, `sh`).
#[must_use]
pub fn default_shell_name() -> String {
    let shell = resolve_interactive_shell();
    Path::new(&shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sh")
        .to_string()
}

/// Resolves a guaranteed-existing directory for spawning a real PTY shell:
/// prefers `preferred` when it exists on disk, then the process current working directory,
/// then `$HOME`, and finally the system temp directory.
#[must_use]
pub fn resolve_terminal_cwd(preferred: Option<&str>) -> PathBuf {
    if let Some(dir) = preferred.and_then(resolve_existing_dir) {
        return dir;
    }
    if let Ok(cwd) = std::env::current_dir()
        && cwd.is_dir()
    {
        return cwd;
    }
    if let Some(home) = resolve_existing_dir("~") {
        return home;
    }
    std::env::temp_dir()
}

/// Formats an absolute working directory path compactly (collapsing `$HOME` to `~`).
#[must_use]
pub fn display_short_cwd(cwd: &str) -> String {
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        if cwd == home {
            return "~".to_string();
        }
        if let Some(rest) = cwd.strip_prefix(&home)
            && rest.starts_with('/')
        {
            return format!("~{rest}");
        }
    }
    cwd.to_string()
}

/// Translates a GPUI keyboard event into VT100/ANSI byte sequences for a live PTY.
#[must_use]
pub fn encode_keystroke_to_pty(
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Option<Vec<u8>> {
    if ctrl {
        match key {
            "up" => return Some(b"\x1b[1;5A".to_vec()),
            "down" => return Some(b"\x1b[1;5B".to_vec()),
            "right" => return Some(b"\x1b[1;5C".to_vec()),
            "left" => return Some(b"\x1b[1;5D".to_vec()),
            "space" => return Some(vec![0x00]),
            _ => {}
        }
        if key.len() == 1 {
            let b = key.as_bytes()[0].to_ascii_lowercase();
            if b.is_ascii_lowercase() {
                return Some(vec![b - b'a' + 1]);
            }
            match b {
                b'[' => return Some(vec![0x1b]),
                b'\\' => return Some(vec![0x1c]),
                b']' => return Some(vec![0x1d]),
                b'6' | b'^' => return Some(vec![0x1e]),
                b'-' | b'_' | b'/' => return Some(vec![0x1f]),
                b' ' => return Some(vec![0x00]),
                _ => {}
            }
        }
        return None;
    }

    if alt {
        match key {
            "up" => return Some(b"\x1b[1;3A".to_vec()),
            "down" => return Some(b"\x1b[1;3B".to_vec()),
            "right" => return Some(b"\x1b[1;3C".to_vec()),
            "left" => return Some(b"\x1b[1;3D".to_vec()),
            "backspace" => return Some(b"\x1b\x7f".to_vec()),
            _ => {}
        }
    }

    if shift && key == "tab" {
        return Some(b"\x1b[Z".to_vec());
    }

    let seq: Option<&'static [u8]> = match key {
        "enter" => Some(b"\r"),
        "backspace" => Some(b"\x7f"),
        "tab" => Some(b"\t"),
        "escape" => Some(b"\x1b"),
        "up" => Some(b"\x1b[A"),
        "down" => Some(b"\x1b[B"),
        "right" => Some(b"\x1b[C"),
        "left" => Some(b"\x1b[D"),
        "home" => Some(b"\x1b[H"),
        "end" => Some(b"\x1b[F"),
        "insert" => Some(b"\x1b[2~"),
        "delete" => Some(b"\x1b[3~"),
        "pageup" => Some(b"\x1b[5~"),
        "pagedown" => Some(b"\x1b[6~"),
        "f1" => Some(b"\x1bOP"),
        "f2" => Some(b"\x1bOQ"),
        "f3" => Some(b"\x1bOR"),
        "f4" => Some(b"\x1bOS"),
        "f5" => Some(b"\x1b[15~"),
        "f6" => Some(b"\x1b[17~"),
        "f7" => Some(b"\x1b[18~"),
        "f8" => Some(b"\x1b[19~"),
        "f9" => Some(b"\x1b[20~"),
        "f10" => Some(b"\x1b[21~"),
        "f11" => Some(b"\x1b[23~"),
        "f12" => Some(b"\x1b[24~"),
        "space" => Some(b" "),
        _ => None,
    };
    if let Some(bytes) = seq {
        return Some(bytes.to_vec());
    }

    if let Some(ch) = key_char.filter(|s| !s.is_empty()) {
        if alt {
            let mut out = Vec::with_capacity(ch.len() + 1);
            out.push(0x1b);
            out.extend_from_slice(ch.as_bytes());
            return Some(out);
        }
        return Some(ch.as_bytes().to_vec());
    }
    None
}

/// Real `alacritty_terminal` VT100/ANSI emulator backing the QioQio desktop terminal drawer.
pub struct EmbeddedTerminal {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub remote_host: Option<String>,
    cols: usize,
    rows: usize,
    term: Term<VoidListener>,
    processor: Processor,
    pty: Option<PtySessionHandle>,
    pty_status: Arc<Mutex<PtyStatus>>,
}

impl EmbeddedTerminal {
    pub fn new(id: impl Into<String>, title: impl Into<String>, cwd: impl Into<String>) -> Self {
        let cols = 108;
        let rows = 18;
        let dims = TermDims {
            columns: cols,
            screen_lines: rows,
        };
        Self {
            id: id.into(),
            title: title.into(),
            cwd: cwd.into(),
            remote_host: None,
            cols,
            rows,
            term: Term::new(TermConfig::default(), &dims, VoidListener),
            processor: Processor::new(),
            pty: None,
            pty_status: Arc::new(Mutex::new(PtyStatus::Idle)),
        }
    }

    #[must_use]
    pub fn has_live_pty(&self) -> bool {
        self.pty.as_ref().is_some_and(PtySessionHandle::is_alive)
    }

    /// Working directory of the actual PTY shell, when the OS exposes it.
    ///
    /// Never infer this from typed `cd` commands, process output, or the active thread:
    /// the shell may reject a command, and a terminal can outlive a workspace switch.
    #[must_use]
    pub fn live_shell_cwd(&self) -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            let shell = self.pty.as_ref().filter(|pty| pty.is_alive())?;
            let pid = shell.shell_pid.load(Ordering::Acquire);
            if pid != 0 {
                return std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
            }
        }
        None
    }

    #[must_use]
    pub fn pty_shell_name(&self) -> Option<&str> {
        self.pty
            .as_ref()
            .filter(|p| p.is_alive())
            .map(|p| p.shell_name.as_str())
    }

    #[must_use]
    pub fn pty_status(&self) -> PtyStatus {
        if let Some(shell) = self.pty_shell_name() {
            return PtyStatus::Running {
                shell: shell.to_string(),
            };
        }
        self.pty_status
            .lock()
            .map(|g| g.clone())
            .unwrap_or(PtyStatus::Idle)
    }

    #[must_use]
    pub fn cols(&self) -> usize {
        self.cols
    }

    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    #[must_use]
    pub fn show_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::SHOW_CURSOR)
    }

    #[must_use]
    pub fn is_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Starts a persistent interactive shell (`$SHELL`) in a real OS PTY.
    /// Automatically resolves `cwd` to a real existing directory on disk (`cwd` -> process cwd -> `$HOME` -> temp)
    /// so the terminal always connects to a genuine interactive shell instead of a demo stub.
    /// Returns a byte receiver that should be drained into [`Self::feed_bytes`].
    pub fn start_pty_session(
        &mut self,
        rt: &Arc<tokio::runtime::Runtime>,
    ) -> Option<mpsc::UnboundedReceiver<Vec<u8>>> {
        if self.has_live_pty() {
            return None;
        }
        let dir = resolve_terminal_cwd(Some(&self.cwd));
        self.cwd = dir.display().to_string();
        self.clear();

        let shell_path = resolve_interactive_shell();
        let shell_name = Path::new(&shell_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sh")
            .to_string();

        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<PtyControl>();
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let alive = Arc::new(AtomicBool::new(true));
        let alive_task = alive.clone();
        #[cfg(target_os = "linux")]
        let shell_pid = Arc::new(AtomicU32::new(0));
        #[cfg(target_os = "linux")]
        let shell_pid_task = shell_pid.clone();
        let status_shared = Arc::new(Mutex::new(PtyStatus::Running {
            shell: shell_name.clone(),
        }));
        self.pty_status = status_shared.clone();

        let cols = self.cols.clamp(20, u16::MAX as usize) as u16;
        let rows = self.rows.clamp(4, u16::MAX as usize) as u16;
        let shell_for_spawn = shell_path.clone();
        let shell_name_task = shell_name.clone();

        rt.spawn(async move {
            let mut cmd = PtyCommand::new(&shell_for_spawn);
            #[cfg(target_os = "macos")]
            isolate_apple_terminal_session(&mut cmd, std::env::var_os("TERM_PROGRAM").as_deref());
            cmd.current_dir(&dir)
                .env("TERM", "xterm-256color")
                .env("COLORTERM", "truecolor")
                .env("CLICOLOR", "1")
                .env("CARGO_TERM_COLOR", "always")
                .size(PtySize::new(rows, cols));

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(err) => {
                    alive_task.store(false, Ordering::SeqCst);
                    let err_str = err.to_string();
                    if let Ok(mut st) = status_shared.lock() {
                        *st = PtyStatus::Failed {
                            shell: shell_name_task.clone(),
                            error: err_str.clone(),
                        };
                    }
                    let msg = format!(
                        "\x1b[31mfailed starting PTY shell `{shell_for_spawn}`: {err_str}\x1b[0m\r\n"
                    );
                    let _ = out_tx.send(msg.into_bytes());
                    return;
                }
            };

            #[cfg(target_os = "linux")]
            shell_pid_task.store(child.id(), Ordering::Release);

            let reader = match child.take_reader() {
                Ok(Some(r)) => r,
                _ => {
                    alive_task.store(false, Ordering::SeqCst);
                    if let Ok(mut st) = status_shared.lock() {
                        *st = PtyStatus::Failed {
                            shell: shell_name_task.clone(),
                            error: "PTY reader unavailable".to_string(),
                        };
                    }
                    drop(child);
                    return;
                }
            };
            let mut writer = match child.take_writer() {
                Ok(Some(w)) => w,
                _ => {
                    alive_task.store(false, Ordering::SeqCst);
                    if let Ok(mut st) = status_shared.lock() {
                        *st = PtyStatus::Failed {
                            shell: shell_name_task.clone(),
                            error: "PTY writer unavailable".to_string(),
                        };
                    }
                    drop(child);
                    return;
                }
            };

            let tx_read = out_tx.clone();
            let mut read_task = tokio::spawn(async move {
                let mut reader = reader;
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if tx_read.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });

            let mut graceful_exit = false;
            let mut wait_tick = tokio::time::interval(Duration::from_millis(250));
            wait_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip immediate initial tick.
            wait_tick.tick().await;

            loop {
                tokio::select! {
                    maybe_ctrl = ctrl_rx.recv() => {
                        match maybe_ctrl {
                            Some(PtyControl::Input(bytes)) => {
                                if writer.write_input(&bytes).await.is_err() {
                                    break;
                                }
                            }
                            Some(PtyControl::Resize { cols, rows }) => {
                                let _ = child.resize(PtySize::new(rows, cols));
                            }
                            Some(PtyControl::Shutdown) | None => {
                                break;
                            }
                        }
                    }
                    _ = &mut read_task => {
                        graceful_exit = true;
                        let exit_status = match child.try_wait() {
                            Ok(Some(st)) => Some(st),
                            _ => tokio::time::timeout(Duration::from_millis(200), child.wait())
                                .await
                                .ok()
                                .and_then(Result::ok),
                        };
                        let exit_code = exit_status
                            .as_ref()
                            .and_then(std::process::ExitStatus::code);
                        if let Ok(mut st) = status_shared.lock() {
                            *st = PtyStatus::Exited {
                                shell: shell_name_task.clone(),
                                code: exit_code,
                            };
                        }
                        let summary = match exit_status {
                            Some(status) if status.success() => "\r\n\x1b[90m[shell exited (0)]\x1b[0m\r\n".to_string(),
                            Some(status) => format!(
                                "\r\n\x1b[33m[shell exited ({})]\x1b[0m\r\n",
                                status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".to_string())
                            ),
                            None => "\r\n\x1b[90m[shell closed]\x1b[0m\r\n".to_string(),
                        };
                        let _ = out_tx.send(summary.into_bytes());
                        break;
                    }
                    _ = wait_tick.tick() => {
                        if let Ok(Some(status)) = child.try_wait() {
                            graceful_exit = true;
                            let _ = tokio::time::timeout(Duration::from_millis(120), &mut read_task).await;
                            let exit_code = status.code();
                            if let Ok(mut st) = status_shared.lock() {
                                *st = PtyStatus::Exited {
                                    shell: shell_name_task.clone(),
                                    code: exit_code,
                                };
                            }
                            let summary = if status.success() {
                                "\r\n\x1b[90m[shell exited (0)]\x1b[0m\r\n".to_string()
                            } else {
                                format!(
                                    "\r\n\x1b[33m[shell exited ({})]\x1b[0m\r\n",
                                    exit_code.map(|c| c.to_string()).unwrap_or_else(|| "signal".to_string())
                                )
                            };
                            let _ = out_tx.send(summary.into_bytes());
                            break;
                        }
                    }
                }
            }

            alive_task.store(false, Ordering::SeqCst);
            if !graceful_exit
                && let Ok(mut st) = status_shared.lock()
                && matches!(*st, PtyStatus::Running { .. })
            {
                *st = PtyStatus::Idle;
            }
            drop(writer);
            drop(child);
            read_task.abort();
        });

        self.pty = Some(PtySessionHandle {
            ctrl_tx,
            alive,
            shell_name,
            #[cfg(target_os = "linux")]
            shell_pid,
        });
        Some(out_rx)
    }

    /// Starts a persistent interactive shell on a Remote SSH host over `qioqio-remote-server`
    /// (`MuxChannelKind::Pty`), streaming remote VT100 bytes directly into `alacritty_terminal`.
    pub fn start_remote_pty_session(
        &mut self,
        rt: &Arc<tokio::runtime::Runtime>,
        target: crate::state::live_turn::RemoteSshTurnTarget,
    ) -> Option<mpsc::UnboundedReceiver<Vec<u8>>> {
        if self.has_live_pty() {
            return None;
        }
        let host_label = target.host_spec.clone();
        let remote_cwd = target.remote_workdir.clone();
        self.remote_host = Some(host_label.clone());
        self.cwd = remote_cwd.clone();
        self.clear();

        let shell_name = format!("ssh:{host_label}");
        let (ctrl_tx, mut ctrl_rx) = mpsc::unbounded_channel::<PtyControl>();
        let (out_tx, out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let alive = Arc::new(AtomicBool::new(true));
        let alive_task = alive.clone();
        #[cfg(target_os = "linux")]
        let shell_pid = Arc::new(AtomicU32::new(0));
        let status_shared = Arc::new(Mutex::new(PtyStatus::Running {
            shell: shell_name.clone(),
        }));
        self.pty_status = status_shared.clone();

        let cols = self.cols.clamp(20, u16::MAX as usize) as u16;
        let rows = self.rows.clamp(4, u16::MAX as usize) as u16;
        let shell_name_task = shell_name.clone();

        rt.spawn(async move {
            use qioqio_daemon::{
                PtyFrame, PtyOpenRequest, RemoteHostClient, RemoteInstallStrategy, RemotePath,
                SshBootstrapConfig, SshHostSpec,
            };

            let host_spec = match SshHostSpec::parse(&target.host_spec) {
                Ok(h) => h,
                Err(err) => {
                    alive_task.store(false, Ordering::SeqCst);
                    let err_str = err.to_string();
                    if let Ok(mut st) = status_shared.lock() {
                        *st = PtyStatus::Failed {
                            shell: shell_name_task,
                            error: err_str.clone(),
                        };
                    }
                    let _ = out_tx.send(
                        format!("\x1b[31mInvalid SSH host: {err_str}\x1b[0m\r\n").into_bytes(),
                    );
                    return;
                }
            };
            let canonical_key = host_spec.canonical_spec();
            let needs_tunnel = target.local_llm_gateway_addr.is_some();
            let reusable = target
                .client
                .filter(|c| !c.is_closed() && (!needs_tunnel || c.has_llm_tunnel()));

            let client = if let Some(c) = reusable {
                c
            } else {
                let _ = out_tx.send(
                    format!("\x1b[90m[connecting to {canonical_key}…]\x1b[0m\r\n").into_bytes(),
                );
                let cfg = SshBootstrapConfig {
                    remote_binary_override: target.remote_binary_override,
                    local_llm_gateway_addr: target.local_llm_gateway_addr,
                    accept_new_host_key: target.accept_new_host_key,
                    ..SshBootstrapConfig::default()
                };
                match RemoteHostClient::connect_or_bootstrap(
                    &host_spec,
                    &cfg,
                    &RemoteInstallStrategy::AutoPushLocal,
                )
                .await
                {
                    Ok(c) => {
                        let arc = Arc::new(c);
                        if let Some(slot) = &target.on_connected
                            && let Ok(mut guard) = slot.lock()
                            && let Some(sender) = guard.take()
                        {
                            let _ = sender.send((canonical_key.clone(), Arc::clone(&arc)));
                        }
                        arc
                    }
                    Err(err) => {
                        alive_task.store(false, Ordering::SeqCst);
                        let err_str = err.to_string();
                        if let Ok(mut st) = status_shared.lock() {
                            *st = PtyStatus::Failed {
                                shell: shell_name_task,
                                error: err_str.clone(),
                            };
                        }
                        let _ = out_tx.send(
                            format!(
                                "\x1b[31mFailed connecting remote SSH PTY ({canonical_key}): {err_str}\x1b[0m\r\n"
                            )
                            .into_bytes(),
                        );
                        return;
                    }
                }
            };

            let stream = match client
                .open_pty(PtyOpenRequest {
                    cwd: RemotePath::from(remote_cwd.clone()),
                    shell: None,
                    cols,
                    rows,
                })
                .await
            {
                Ok(s) => s,
                Err(err) => {
                    alive_task.store(false, Ordering::SeqCst);
                    let err_str = err.to_string();
                    if let Ok(mut st) = status_shared.lock() {
                        *st = PtyStatus::Failed {
                            shell: shell_name_task,
                            error: err_str.clone(),
                        };
                    }
                    let _ = out_tx.send(
                        format!(
                            "\x1b[31mFailed opening remote PTY at {canonical_key}:{remote_cwd}: {err_str}\x1b[0m\r\n"
                        )
                        .into_bytes(),
                    );
                    return;
                }
            };

            let (rd, mut wr) = tokio::io::split(stream.into_async_io());
            let mut lines = BufReader::new(rd).lines();
            let mut graceful_exit = false;

            loop {
                tokio::select! {
                    maybe_ctrl = ctrl_rx.recv() => {
                        match maybe_ctrl {
                            Some(PtyControl::Input(bytes)) => {
                                let frame = PtyFrame::Input {
                                    data_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
                                };
                                if let Ok(mut raw) = serde_json::to_vec(&frame) {
                                    raw.push(b'\n');
                                    if wr.write_all(&raw).await.is_err() || wr.flush().await.is_err() {
                                        break;
                                    }
                                }
                            }
                            Some(PtyControl::Resize { cols, rows }) => {
                                let frame = PtyFrame::Resize { cols, rows };
                                if let Ok(mut raw) = serde_json::to_vec(&frame) {
                                    raw.push(b'\n');
                                    let _ = wr.write_all(&raw).await;
                                    let _ = wr.flush().await;
                                }
                            }
                            Some(PtyControl::Shutdown) | None => {
                                break;
                            }
                        }
                    }
                    line_res = lines.next_line() => {
                        match line_res {
                            Ok(Some(line)) => {
                                let Ok(frame) = serde_json::from_str::<PtyFrame>(line.trim()) else {
                                    continue;
                                };
                                match frame {
                                    PtyFrame::Output { data_b64 } => {
                                        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data_b64)
                                            && out_tx.send(bytes).is_err()
                                        {
                                            break;
                                        }
                                    }
                                    PtyFrame::Exit { code } => {
                                        graceful_exit = true;
                                        if let Ok(mut st) = status_shared.lock() {
                                            *st = PtyStatus::Exited {
                                                shell: shell_name_task.clone(),
                                                code,
                                            };
                                        }
                                        let summary = match code {
                                            Some(0) => "\r\n\x1b[90m[remote shell exited (0)]\x1b[0m\r\n".to_owned(),
                                            Some(c) => format!("\r\n\x1b[33m[remote shell exited ({c})]\x1b[0m\r\n"),
                                            None => "\r\n\x1b[90m[remote shell closed]\x1b[0m\r\n".to_owned(),
                                        };
                                        let _ = out_tx.send(summary.into_bytes());
                                        break;
                                    }
                                    PtyFrame::Error { message } => {
                                        graceful_exit = true;
                                        if let Ok(mut st) = status_shared.lock() {
                                            *st = PtyStatus::Failed {
                                                shell: shell_name_task.clone(),
                                                error: message.clone(),
                                            };
                                        }
                                        let _ = out_tx.send(
                                            format!("\r\n\x1b[31m[remote PTY error: {message}]\x1b[0m\r\n")
                                                .into_bytes(),
                                        );
                                        break;
                                    }
                                    PtyFrame::Input { .. } | PtyFrame::Resize { .. } => {}
                                }
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
            }

            let _ = wr.shutdown().await;
            alive_task.store(false, Ordering::SeqCst);
            if !graceful_exit
                && let Ok(mut st) = status_shared.lock()
                && matches!(*st, PtyStatus::Running { .. })
            {
                *st = PtyStatus::Idle;
            }
        });

        self.pty = Some(PtySessionHandle {
            ctrl_tx,
            alive,
            shell_name,
            #[cfg(target_os = "linux")]
            shell_pid,
        });
        Some(out_rx)
    }

    pub fn write_pty_bytes(&self, bytes: &[u8]) -> bool {
        self.pty
            .as_ref()
            .is_some_and(|p| p.send_input(bytes.to_vec()))
    }

    pub fn send_pty_line(&self, line: &str) -> bool {
        let mut payload = line.as_bytes().to_vec();
        payload.push(b'\r');
        self.write_pty_bytes(&payload)
    }

    pub fn send_ctrl_c(&self) -> bool {
        self.write_pty_bytes(b"\x03")
    }

    pub fn stop_pty(&mut self) {
        self.pty = None;
        if let Ok(mut st) = self.pty_status.lock() {
            *st = PtyStatus::Idle;
        }
    }

    pub fn set_cwd(&mut self, cwd: impl Into<String>) {
        self.cwd = cwd.into();
    }

    /// Executes a real shell command inside `cwd` on disk, streaming stdout + stderr bytes
    /// with CRLF normalization into `alacritty_terminal`. Handles `cd <dir>` inline.
    pub fn spawn_real_command(
        &mut self,
        rt: &Arc<tokio::runtime::Runtime>,
        raw_cmd: &str,
    ) -> Option<mpsc::UnboundedReceiver<Vec<u8>>> {
        let dir = resolve_existing_dir(&self.cwd)?;
        let cmd = raw_cmd.trim();
        let prompt_line = format!(
            "\x1b[32m➜\x1b[0m \x1b[1;34m{}\x1b[0m \x1b[37m{}\x1b[0m\r\n",
            self.cwd, cmd
        );
        self.feed_bytes(prompt_line.as_bytes());

        if cmd.is_empty() {
            return None;
        }
        if cmd == "clear" || cmd == "cls" {
            self.clear();
            return None;
        }
        if let Some(target) = cmd.strip_prefix("cd ").map(str::trim) {
            let next = if target.starts_with('/') || target.starts_with('~') {
                resolve_existing_dir(target)
            } else {
                let joined = dir.join(target);
                joined.canonicalize().ok().filter(|p| p.is_dir())
            };
            match next {
                Some(new_dir) => {
                    self.cwd = new_dir.display().to_string();
                }
                None => {
                    let msg = format!("\x1b[31mcd: no such directory: {target}\x1b[0m\r\n");
                    self.feed_bytes(msg.as_bytes());
                }
            }
            return None;
        }

        let (tx, rx) = mpsc::unbounded_channel();
        let cmd_owned = cmd.to_string();
        rt.spawn(async move {
            run_shell_stream(&dir, &cmd_owned, tx).await;
        });
        Some(rx)
    }

    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        self.processor.advance(&mut self.term, bytes);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(20);
        let rows = rows.max(4);
        if self.cols == cols && self.rows == rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        let dims = TermDims {
            columns: cols,
            screen_lines: rows,
        };
        self.term.resize(dims);
        if let Some(pty) = &self.pty {
            pty.send_resize(cols, rows);
        }
    }

    pub fn clear(&mut self) {
        // Alacritty can move the cleared viewport into scrollback for ED 2.
        // Clear the viewport first so resizing cannot restore a blank top row.
        self.feed_bytes(b"\x1b[2J\x1b[3J\x1b[H");
    }

    pub fn cursor_position(&self) -> (usize, usize) {
        let point = self.term.grid().cursor.point;
        (point.line.0.max(0) as usize, point.column.0)
    }

    pub fn inject_mock_build_burst(&mut self) {
        let stream = "\r\n\x1b[1;32m   Compiling\x1b[0m qioqio-core v0.7.0\r\n\
                      \x1b[1;32m   Compiling\x1b[0m qioqio-desktop v0.7.0\r\n\
                      \x1b[1;36m    Finished\x1b[0m `dev` profile [unoptimized + debuginfo] in 1.42s\r\n\
                      \x1b[1;32m     Running\x1b[0m unittests src/lib.rs (24 passed; 0 failed)\r\n";
        self.feed_bytes(stream.as_bytes());
    }

    pub fn execute_mock_command(&mut self, raw_cmd: &str) {
        let cmd = raw_cmd.trim();
        let prompt_line = format!(
            "\x1b[32m➜\x1b[0m \x1b[1;34m{}\x1b[0m \x1b[37m{}\x1b[0m\r\n",
            self.cwd, cmd
        );
        self.feed_bytes(prompt_line.as_bytes());

        match cmd {
            "" => {}
            "clear" | "cls" => {
                self.clear();
            }
            "help" => {
                self.feed_bytes(
                    b"\x1b[1;33mMock Shell Commands:\x1b[0m\r\n\
                      \x1b[36m  git status\x1b[0m    Inspect worktree dirty files\r\n\
                      \x1b[36m  git log\x1b[0m       Show recent checkpoint commits\r\n\
                      \x1b[36m  cargo test\x1b[0m    Simulate workspace test suite\r\n\
                      \x1b[36m  ls\x1b[0m            List workspace crates\r\n\
                      \x1b[36m  ansi\x1b[0m          Render 16-color + RGB truecolor test\r\n\
                      \x1b[36m  clear\x1b[0m         Clear terminal screen\r\n",
                );
            }
            "ls" => {
                self.feed_bytes(
                    b"\x1b[1;34madapters/\x1b[0m  \x1b[1;34mcli/\x1b[0m  \x1b[1;34mcore/\x1b[0m  \x1b[1;34mdaemon/\x1b[0m  \x1b[1;32mdesktop/\x1b[0m  \x1b[1;34mevals/\x1b[0m  \x1b[1;34mllm/\x1b[0m  \x1b[1;34mplugins/\x1b[0m  \x1b[1;34mprofiles/\x1b[0m  \x1b[1;34msandbox/\x1b[0m  \x1b[1;34mtools/\x1b[0m\r\n",
                );
            }
            "git status" => {
                self.feed_bytes(
                    b"On branch \x1b[1;35mqioqio/gpui-desktop\x1b[0m\r\n\
                      Changes to be committed:\r\n\
                      \x1b[32m\tmodified:   crates/core/src/engine.rs\x1b[0m\r\n\
                      Changes not staged for commit:\r\n\
                      \x1b[31m\tmodified:   apps/web/src/components/DiffPanel.tsx\x1b[0m\r\n\
                      Untracked files:\r\n\
                      \x1b[33m\tprofiles/scenarios/software-dev.toml\x1b[0m\r\n",
                );
            }
            "git log" => {
                self.feed_bytes(
                    b"\x1b[33m9f2a1c4\x1b[0m (HEAD -> qioqio/gpui-desktop) feat(desktop): add QioQio GPUI shell\r\n\
                      \x1b[33m7b0e8d1\x1b[0m (refs/qioqio/checkpoints/turn-2) checkpoint: durable pre-turn snapshot\r\n\
                      \x1b[33m4c11a90\x1b[0m (main) chore: release v0.7.0\r\n",
                );
            }
            "cargo test" | "cargo check" => {
                self.inject_mock_build_burst();
            }
            "ansi" => {
                self.feed_bytes(
                    b"\x1b[31mRED \x1b[32mGREEN \x1b[33mYELLOW \x1b[34mBLUE \x1b[35mMAGENTA \x1b[36mCYAN \x1b[38;2;99;102;241mTRUECOLOR-INDIGO\x1b[0m\r\n",
                );
            }
            other => {
                let msg = format!(
                    "\x1b[90m[mock-pty]\x1b[0m executed `{other}` -> \x1b[32mexit 0\x1b[0m\r\n"
                );
                self.feed_bytes(msg.as_bytes());
            }
        }
    }

    /// Extracts visible grid rows from `alacritty_terminal::Term` into merged styled spans.
    pub fn snapshot_lines(&self) -> Vec<TerminalRenderLine> {
        self.snapshot_viewport(0).lines
    }

    /// Extracts scrollback history (up to `max_history` rows in normal mode) + active viewport rows
    /// along with the active cursor `(line_idx, col)` for interactive rendering.
    pub fn snapshot_viewport(&self, max_history: usize) -> TerminalViewportSnapshot {
        let grid = self.term.grid();
        let alt_screen = self.is_alt_screen();
        let history_take = if alt_screen {
            0
        } else {
            grid.history_size().min(max_history)
        };
        let total = history_take + self.rows;
        let mut lines = Vec::with_capacity(total);

        let cursor_point = grid.cursor.point;
        let cursor_screen_row = cursor_point.line.0.max(0) as usize;
        let cursor_line_idx = history_take + cursor_screen_row.min(self.rows.saturating_sub(1));
        let cursor_grid_col = cursor_point.column.0.min(self.cols.saturating_sub(1));
        let mut cursor_char_col = cursor_grid_col;

        for idx in 0..total {
            let line = Line(idx as i32 - history_take as i32);
            let mut spans: Vec<TerminalSpan> = Vec::new();
            let mut emitted_chars = 0usize;
            let is_cursor_row = idx == cursor_line_idx;
            for col in 0..self.cols {
                if is_cursor_row && col == cursor_grid_col {
                    cursor_char_col = emitted_chars;
                }
                let cell = &grid[line][Column(col)];
                if cell.flags.contains(CellFlags::WIDE_CHAR_SPACER) {
                    continue;
                }
                emitted_chars += 1;
                let mut fg = map_color(cell.fg, true);
                let mut bg = map_color(cell.bg, false);
                if cell.flags.contains(CellFlags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let bold = cell.flags.contains(CellFlags::BOLD);
                let dim = cell.flags.contains(CellFlags::DIM);

                if let Some(last) = spans.last_mut()
                    && last.fg == fg
                    && last.bg == bg
                    && last.bold == bold
                    && last.dim == dim
                {
                    last.text.push(cell.c);
                } else {
                    let mut text = String::with_capacity(16);
                    text.push(cell.c);
                    spans.push(TerminalSpan {
                        text,
                        fg,
                        bg,
                        bold,
                        dim,
                    });
                }
            }

            // Trim trailing default-background whitespace for clean rendering.
            while let Some(last) = spans.last_mut() {
                if last.bg == TerminalColor::DefaultBg {
                    let trimmed = last.text.trim_end_matches(' ');
                    if trimmed.is_empty() {
                        spans.pop();
                    } else {
                        last.text.truncate(trimmed.len());
                        break;
                    }
                } else {
                    break;
                }
            }

            lines.push(TerminalRenderLine { row: idx, spans });
        }

        // In normal screen mode, trim trailing completely blank lines below the cursor
        // while keeping at least the cursor row so the live cursor stays visible.
        if !alt_screen {
            let keep_min = (cursor_line_idx + 1).max(1).min(lines.len());
            while lines.len() > keep_min && lines.last().is_some_and(|l| l.spans.is_empty()) {
                lines.pop();
            }
        }

        let cursor = self
            .show_cursor()
            .then_some((cursor_line_idx.min(lines.len().saturating_sub(1)), cursor_char_col));
        TerminalViewportSnapshot { lines, cursor }
    }

    pub fn plain_text_snapshot(&self) -> String {
        self.snapshot_lines()
            .into_iter()
            .map(|line| {
                line.spans
                    .into_iter()
                    .map(|s| s.text)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Normalizes bare `\n` bytes into `\r\n` so `alacritty_terminal` resets column to 0 on every line.
fn normalize_crlf(chunk: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(chunk.len() + 16);
    let mut prev = 0u8;
    for &b in chunk {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    out
}

async fn run_shell_stream(dir: &Path, cmd: &str, tx: mpsc::UnboundedSender<Vec<u8>>) {
    let mut command = Command::new("sh");
    command
        .arg("-lc")
        .arg(cmd)
        .current_dir(dir)
        .env("CLICOLOR_FORCE", "1")
        .env("CARGO_TERM_COLOR", "always")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("\x1b[31mfailed to launch shell: {err}\x1b[0m\r\n");
            let _ = tx.send(msg.into_bytes());
            return;
        }
    };
    #[cfg(unix)]
    let child_pid = child.id();

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let tx_out = tx.clone();
    let out_task = tokio::spawn(async move {
        if let Some(mut reader) = stdout {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if tx_out.send(normalize_crlf(&buf[..n])).is_err() {
                    break;
                }
            }
        }
    });

    let tx_err = tx.clone();
    let err_task = tokio::spawn(async move {
        if let Some(mut reader) = stderr {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if tx_err.send(normalize_crlf(&buf[..n])).is_err() {
                    break;
                }
            }
        }
    });

    let _ = tokio::join!(out_task, err_task);
    if tx.is_closed() {
        #[cfg(unix)]
        if let Some(pid) = child_pid.filter(|&p| p > 1) {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = child.kill().await;
    }
    if let Ok(status) = child.wait().await
        && !status.success()
    {
        let code = status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".to_string());
        let msg = format!("\x1b[31m[exit {code}]\x1b[0m\r\n");
        let _ = tx.send(msg.into_bytes());
    }
}

fn map_color(color: AnsiColor, is_fg: bool) -> TerminalColor {
    match color {
        AnsiColor::Named(named) => match named {
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => {
                TerminalColor::DefaultFg
            }
            NamedColor::Background => TerminalColor::DefaultBg,
            NamedColor::Black | NamedColor::DimBlack => TerminalColor::Ansi(0),
            NamedColor::Red | NamedColor::DimRed => TerminalColor::Ansi(1),
            NamedColor::Green | NamedColor::DimGreen => TerminalColor::Ansi(2),
            NamedColor::Yellow | NamedColor::DimYellow => TerminalColor::Ansi(3),
            NamedColor::Blue | NamedColor::DimBlue => TerminalColor::Ansi(4),
            NamedColor::Magenta | NamedColor::DimMagenta => TerminalColor::Ansi(5),
            NamedColor::Cyan | NamedColor::DimCyan => TerminalColor::Ansi(6),
            NamedColor::White | NamedColor::DimWhite => TerminalColor::Ansi(7),
            NamedColor::BrightBlack => TerminalColor::Ansi(8),
            NamedColor::BrightRed => TerminalColor::Ansi(9),
            NamedColor::BrightGreen => TerminalColor::Ansi(10),
            NamedColor::BrightYellow => TerminalColor::Ansi(11),
            NamedColor::BrightBlue => TerminalColor::Ansi(12),
            NamedColor::BrightMagenta => TerminalColor::Ansi(13),
            NamedColor::BrightCyan => TerminalColor::Ansi(14),
            NamedColor::BrightWhite => TerminalColor::Ansi(15),
            NamedColor::Cursor => {
                if is_fg {
                    TerminalColor::DefaultFg
                } else {
                    TerminalColor::DefaultBg
                }
            }
        },
        AnsiColor::Indexed(idx) => TerminalColor::Ansi(idx),
        AnsiColor::Spec(rgb) => TerminalColor::Rgb(rgb.r, rgb.g, rgb.b),
    }
}

// A .command launcher can pass Terminal.app's identity to a new, unrelated PTY.
// macOS /etc/zshrc would then restore and save the launcher's shell session.
#[cfg(any(target_os = "macos", test))]
fn isolate_apple_terminal_session(cmd: &mut PtyCommand, parent: Option<&std::ffi::OsStr>) {
    if parent == Some(std::ffi::OsStr::new("Apple_Terminal")) {
        cmd.env("TERM_PROGRAM", "QioQio")
            .env_remove("TERM_PROGRAM_VERSION")
            .env_remove("TERM_SESSION_ID");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_pty_isolates_only_apple_terminal_sessions() {
        use std::ffi::OsStr;

        for parent in [Some("Apple_Terminal"), Some("iTerm.app"), None] {
            let mut cmd = PtyCommand::new("unused");
            isolate_apple_terminal_session(&mut cmd, parent.map(OsStr::new));
            let env: std::collections::BTreeMap<_, _> =
                cmd.owned_mut().command_mut().get_envs().collect();
            if parent == Some("Apple_Terminal") {
                assert_eq!(env.len(), 3);
                assert_eq!(env[OsStr::new("TERM_PROGRAM")], Some(OsStr::new("QioQio")));
                assert_eq!(env[OsStr::new("TERM_PROGRAM_VERSION")], None);
                assert_eq!(env[OsStr::new("TERM_SESSION_ID")], None);
            } else {
                assert!(env.is_empty());
            }
        }
    }

    #[test]
    fn embedded_terminal_clear_does_not_restore_a_blank_row_on_resize() {
        for sizes in [&[(108, 19)][..], &[(50, 10), (50, 11)]] {
            let mut terminal = EmbeddedTerminal::new("fixture", "zsh", "~");
            for _ in 0..40 {
                terminal.feed_bytes(b"before clear\r\n");
            }
            assert!(terminal.term.grid().history_size() > 0);
            terminal.clear();
            for &(cols, rows) in sizes {
                terminal.resize(cols, rows);
            }
            terminal.feed_bytes(b"$ ");
            assert_eq!(terminal.cursor_position(), (0, 2));
            assert_eq!(terminal.term.grid().history_size(), 0);
        }
    }

    #[test]
    fn embedded_pty_preserves_explicit_blank_lines() {
        let mut term = EmbeddedTerminal::new("fixture", "zsh", "~");
        term.clear();
        term.feed_bytes(b"$ ");
        assert_eq!(term.cursor_position(), (0, 2));
        term.clear();
        term.feed_bytes(b"\r\nRestored session: fixture\r\n$ ");
        assert_eq!(term.cursor_position(), (2, 2));
        assert!(
            term.snapshot_lines()[1]
                .spans
                .iter()
                .any(|span| span.text.contains("Restored session: fixture"))
        );
    }

    #[test]
    fn alacritty_terminal_parses_ansi_colors_and_commands() {
        let mut term = EmbeddedTerminal::new("t-1", "zsh", "~/qioqio-harness");
        term.clear();
        term.execute_mock_command("ansi");
        let lines = term.snapshot_lines();
        let has_rgb = lines.iter().any(|l| {
            l.spans
                .iter()
                .any(|s| s.fg == TerminalColor::Rgb(99, 102, 241) && s.text.contains("TRUECOLOR"))
        });
        assert!(has_rgb, "expected RGB truecolor span in alacritty grid");

        term.execute_mock_command("git status");
        let text = term.plain_text_snapshot();
        assert!(text.contains("qioqio/gpui-desktop"));
        assert!(text.contains("crates/core/src/engine.rs"));

        term.clear();
        let after_clear = term.plain_text_snapshot();
        assert!(after_clear.trim().is_empty());
    }

    #[test]
    fn real_shell_command_streams_output_and_handles_cd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("hello.txt"), "qioqio-live-ok\n").unwrap();

        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio rt"));
        let mut term = EmbeddedTerminal::new("t-live", "sh", dir.path().display().to_string());
        assert!(term.plain_text_snapshot().trim().is_empty());
        assert_eq!(term.cwd, dir.path().display().to_string());

        // cd into nested directory
        assert!(term.spawn_real_command(&rt, "cd nested").is_none());
        assert!(term.cwd.ends_with("nested"));

        // Run a real shell command inside nested/
        let mut rx = term
            .spawn_real_command(&rt, "cat hello.txt && printf '\\033[32mOK\\033[0m\\n'")
            .expect("real command stream");
        rt.block_on(async {
            while let Some(chunk) = rx.recv().await {
                term.feed_bytes(&chunk);
            }
        });

        let text = term.plain_text_snapshot();
        assert!(
            text.contains("qioqio-live-ok"),
            "expected real cat output in grid: {text}"
        );
        assert!(
            text.contains("OK"),
            "expected ANSI OK output in grid: {text}"
        );
    }

    #[test]
    fn persistent_pty_preserves_env_and_cwd_across_commands() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("pty_sub");
        std::fs::create_dir_all(&sub).unwrap();

        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio rt"));
        let mut term = EmbeddedTerminal::new("t-pty", "pty", dir.path().display().to_string());
        let mut rx = term
            .start_pty_session(&rt)
            .expect("should spawn persistent PTY");
        assert!(term.has_live_pty());

        // Send commands across separate interactions and verify shell state persists.
        assert!(term.send_pty_line("export QIOQIO_PTY_MARKER=phase2_persistent_ok"));
        assert!(term.send_pty_line("cd pty_sub && pwd && echo $QIOQIO_PTY_MARKER"));
        assert!(term.send_pty_line("exit"));

        rt.block_on(async {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
            loop {
                tokio::select! {
                    chunk = rx.recv() => {
                        match chunk {
                            Some(bytes) => {
                                term.feed_bytes(&bytes);
                                let snap = term.plain_text_snapshot();
                                if snap.contains("phase2_persistent_ok") && snap.contains("pty_sub") {
                                    break;
                                }
                            }
                            None => break,
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
        });

        let text = term.plain_text_snapshot();
        assert!(
            text.contains("phase2_persistent_ok"),
            "expected exported env var to persist in PTY: {text}"
        );
        assert!(
            text.contains("pty_sub"),
            "expected cd directory to persist in PTY: {text}"
        );
        term.stop_pty();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_shell_cwd_tracks_successful_cd_without_replacing_start_directory() {
        let dir = tempfile::tempdir().expect("terminal working directory fixture");
        let sub = dir.path().join("new-directory");
        std::fs::create_dir(&sub).unwrap();
        let expected = sub.canonicalize().unwrap();

        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio runtime"));
        let mut term = EmbeddedTerminal::new("t-cwd", "sh", dir.path().display().to_string());
        assert_eq!(term.live_shell_cwd(), None);
        let mut rx = term.start_pty_session(&rt).expect("spawn interactive PTY");
        assert!(term.send_pty_line("cd new-directory && pwd"));

        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(15), async {
                while term.live_shell_cwd().as_ref() != Some(&expected) {
                    tokio::select! {
                        output = rx.recv() => {
                            term.feed_bytes(&output.expect("PTY still alive"));
                        }
                        _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                    }
                }
            })
            .await
            .expect("the PTY shell should report its changed directory");
        });
        assert_eq!(term.cwd, dir.path().display().to_string());
        term.stop_pty();
        assert_eq!(term.live_shell_cwd(), None);
    }

    #[test]
    fn keystroke_encoder_maps_ctrl_arrows_and_chars() {
        assert_eq!(encode_keystroke_to_pty("c", None, true, false, false), Some(vec![3]));
        assert_eq!(encode_keystroke_to_pty("d", None, true, false, false), Some(vec![4]));
        assert_eq!(encode_keystroke_to_pty("enter", None, false, false, false), Some(b"\r".to_vec()));
        assert_eq!(encode_keystroke_to_pty("up", None, false, false, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(encode_keystroke_to_pty("tab", None, false, false, true), Some(b"\x1b[Z".to_vec()));
        assert_eq!(
            encode_keystroke_to_pty("a", Some("a"), false, false, false),
            Some(b"a".to_vec())
        );
    }

    #[test]
    fn start_pty_falls_back_from_nonexistent_virtual_cwd_to_real_shell() {
        let rt = Arc::new(tokio::runtime::Runtime::new().expect("tokio rt"));
        let mut term = EmbeddedTerminal::new("t-fallback", "zsh", "~/does-not-exist-qioqio-virtual");
        let mut rx = term
            .start_pty_session(&rt)
            .expect("should resolve fallback cwd and spawn real PTY");
        assert!(term.has_live_pty());
        assert!(matches!(term.pty_status(), PtyStatus::Running { .. }));
        assert!(Path::new(&term.cwd).is_dir(), "cwd must resolve to a real existing directory");

        assert!(term.send_pty_line("echo PTY_REAL_FALLBACK_OK && exit"));
        rt.block_on(async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            loop {
                tokio::select! {
                    chunk = rx.recv() => match chunk {
                        Some(bytes) => {
                            term.feed_bytes(&bytes);
                            if term.plain_text_snapshot().contains("PTY_REAL_FALLBACK_OK") {
                                break;
                            }
                        }
                        None => break,
                    },
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
        });
        let text = term.plain_text_snapshot();
        assert!(
            text.contains("PTY_REAL_FALLBACK_OK"),
            "real PTY should execute commands even when initial cwd was virtual: {text}"
        );
        term.stop_pty();
    }

    #[test]
    fn selection_extraction_handles_forward_reverse_and_word_bounds() {
        let mk_line = |row: usize, text: &str| TerminalRenderLine {
            row,
            spans: vec![TerminalSpan {
                text: text.to_owned(),
                fg: TerminalColor::DefaultFg,
                bg: TerminalColor::DefaultBg,
                bold: false,
                dim: false,
            }],
        };
        let lines = vec![
            mk_line(0, "cargo test --locked"),
            mk_line(1, "running 5 tests"),
            mk_line(2, "test result: ok."),
        ];

        // Forward single-line
        let single = TerminalSelection {
            anchor: TerminalGridPos { row: 0, col: 6 },
            focus: TerminalGridPos { row: 0, col: 10 },
            dragging: false,
        };
        assert_eq!(extract_selection_text(&lines, single), "test");

        // Reverse multi-line (focus above anchor)
        let multi_rev = TerminalSelection {
            anchor: TerminalGridPos { row: 2, col: 4 },
            focus: TerminalGridPos { row: 0, col: 11 },
            dragging: false,
        };
        assert_eq!(
            extract_selection_text(&lines, multi_rev),
            "--locked\nrunning 5 tests\ntest"
        );

        // Word bounds on path/flag
        assert_eq!(word_bounds_at("cd /data/git/qioqio-harness && ls", 8), (3, 27));
        assert_eq!(word_bounds_at("cd /data/git/qioqio-harness && ls", 2), (2, 3));
    }

    #[test]
    fn sticky_terminal_scroll_pauses_on_scroll_up_and_resumes_at_bottom() {
        assert!(is_scroll_at_bottom(0.0, 0.0));
        assert!(is_scroll_at_bottom(400.0, -390.0));
        assert!(!is_scroll_at_bottom(400.0, -300.0));

        // Wheel up pauses auto-scroll immediately
        assert!(!evaluate_terminal_scroll_wheel(true, 24.0, 400.0, -400.0));
        // Wheel down mid-history keeps auto-scroll paused until reaching bottom
        assert!(!evaluate_terminal_scroll_wheel(false, -30.0, 400.0, -250.0));
        // Wheel down reaching within bottom threshold resumes auto-scroll
        assert!(evaluate_terminal_scroll_wheel(false, -40.0, 400.0, -370.0));
    }
}
