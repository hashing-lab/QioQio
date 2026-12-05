use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alacritty_terminal::Term;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::Config as TermConfig;
use alacritty_terminal::term::cell::Flags as CellFlags;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Processor};
use rightkit_pty::{PtyCommand, PtySize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::infra::git::resolve_existing_dir;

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

/// Translates a GPUI keyboard event into VT100/ANSI byte sequences for a live PTY.
#[must_use]
pub fn encode_keystroke_to_pty(
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    alt: bool,
) -> Option<Vec<u8>> {
    if ctrl {
        if key.len() == 1 {
            let b = key.as_bytes()[0].to_ascii_lowercase();
            if b.is_ascii_lowercase() {
                return Some(vec![b - b'a' + 1]);
            }
            match b {
                b'[' => return Some(vec![0x1b]),
                b'\\' => return Some(vec![0x1c]),
                b']' => return Some(vec![0x1d]),
                b' ' => return Some(vec![0x00]),
                _ => {}
            }
        }
        return None;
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
        "delete" => Some(b"\x1b[3~"),
        "pageup" => Some(b"\x1b[5~"),
        "pagedown" => Some(b"\x1b[6~"),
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

/// Real `alacritty_terminal` VT100/ANSI emulator backing the T3 Code terminal drawer.
pub struct EmbeddedTerminal {
    pub id: String,
    pub title: String,
    pub cwd: String,
    cols: usize,
    rows: usize,
    term: Term<VoidListener>,
    processor: Processor,
    pty: Option<PtySessionHandle>,
}

impl EmbeddedTerminal {
    pub fn new(id: impl Into<String>, title: impl Into<String>, cwd: impl Into<String>) -> Self {
        let cols = 108;
        let rows = 18;
        let dims = TermDims {
            columns: cols,
            screen_lines: rows,
        };
        let mut instance = Self {
            id: id.into(),
            title: title.into(),
            cwd: cwd.into(),
            cols,
            rows,
            term: Term::new(TermConfig::default(), &dims, VoidListener),
            processor: Processor::new(),
            pty: None,
        };
        instance.feed_banner();
        instance
    }

    #[must_use]
    pub fn has_live_pty(&self) -> bool {
        self.pty.as_ref().is_some_and(PtySessionHandle::is_alive)
    }

    #[must_use]
    pub fn pty_shell_name(&self) -> Option<&str> {
        self.pty
            .as_ref()
            .filter(|p| p.is_alive())
            .map(|p| p.shell_name.as_str())
    }

    /// Starts a persistent interactive shell (`$SHELL`) in a real OS PTY if `cwd` exists on disk.
    /// Returns a byte receiver that should be drained into [`Self::feed_bytes`].
    pub fn start_pty_session(
        &mut self,
        rt: &Arc<tokio::runtime::Runtime>,
    ) -> Option<mpsc::UnboundedReceiver<Vec<u8>>> {
        if self.has_live_pty() {
            return None;
        }
        let dir = resolve_existing_dir(&self.cwd)?;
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
        let cols = self.cols.clamp(20, u16::MAX as usize) as u16;
        let rows = self.rows.clamp(4, u16::MAX as usize) as u16;
        let shell_for_spawn = shell_path.clone();

        rt.spawn(async move {
            let mut cmd = PtyCommand::new(&shell_for_spawn);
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
                    let msg = format!("\x1b[31mfailed starting PTY shell `{shell_for_spawn}`: {err}\x1b[0m\r\n");
                    let _ = out_tx.send(msg.into_bytes());
                    return;
                }
            };

            let reader = match child.take_reader() {
                Ok(Some(r)) => r,
                _ => {
                    alive_task.store(false, Ordering::SeqCst);
                    return;
                }
            };
            let mut writer = match child.take_writer() {
                Ok(Some(w)) => w,
                _ => {
                    alive_task.store(false, Ordering::SeqCst);
                    return;
                }
            };

            let tx_read = out_tx.clone();
            let read_task = tokio::spawn(async move {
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
                    wait_res = child.wait() => {
                        let summary = match wait_res {
                            Ok(status) if status.success() => "\r\n\x1b[90m[shell exited (0)]\x1b[0m\r\n".to_string(),
                            Ok(status) => format!(
                                "\r\n\x1b[33m[shell exited ({})]\x1b[0m\r\n",
                                status.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".to_string())
                            ),
                            Err(_) => "\r\n\x1b[90m[shell closed]\x1b[0m\r\n".to_string(),
                        };
                        let _ = out_tx.send(summary.into_bytes());
                        break;
                    }
                }
            }

            alive_task.store(false, Ordering::SeqCst);
            drop(writer);
            drop(child);
            read_task.abort();
        });

        self.pty = Some(PtySessionHandle {
            ctrl_tx,
            alive,
            shell_name,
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
    }

    fn feed_banner(&mut self) {
        let mode_lbl = if resolve_existing_dir(&self.cwd).is_some() {
            "live shell"
        } else {
            "demo shell"
        };
        let banner = format!(
            "\x1b[1;36mqioqio-desktop\x1b[0m \x1b[90m· alacritty_terminal v0.26 · {} ({})\x1b[0m\r\n\
             \x1b[32m➜\x1b[0m \x1b[1;34m{}\x1b[0m Ready.\r\n",
            mode_lbl, self.title, self.cwd
        );
        self.feed_bytes(banner.as_bytes());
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
        self.feed_bytes(b"\x1b[2J\x1b[H");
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
                    b"On branch \x1b[1;35mt3code/gpui-desktop\x1b[0m\r\n\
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
                    b"\x1b[33m9f2a1c4\x1b[0m (HEAD -> t3code/gpui-desktop) feat(desktop): add T3 Code GPUI shell\r\n\
                      \x1b[33m7b0e8d1\x1b[0m (refs/t3/checkpoints/turn-2) checkpoint: durable pre-turn snapshot\r\n\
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
        let grid = self.term.grid();
        let mut lines = Vec::with_capacity(self.rows);

        for row in 0..self.rows {
            let line = Line(row as i32);
            let mut spans: Vec<TerminalSpan> = Vec::new();
            for col in 0..self.cols {
                let cell = &grid[line][Column(col)];
                if cell.flags.contains(CellFlags::WIDE_CHAR_SPACER) {
                    continue;
                }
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

            lines.push(TerminalRenderLine { row, spans });
        }

        // Trim trailing completely blank lines while preserving at least one visible line.
        while lines.len() > 1 && lines.last().is_some_and(|l| l.spans.is_empty()) {
            lines.pop();
        }
        lines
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
    let mut child = match Command::new("sh")
        .arg("-lc")
        .arg(cmd)
        .current_dir(dir)
        .env("CLICOLOR_FORCE", "1")
        .env("CARGO_TERM_COLOR", "always")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("\x1b[31mfailed to launch shell: {err}\x1b[0m\r\n");
            let _ = tx.send(msg.into_bytes());
            return;
        }
    };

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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(text.contains("t3code/gpui-desktop"));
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
        assert!(term.plain_text_snapshot().contains("live shell"));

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
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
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

    #[test]
    fn keystroke_encoder_maps_ctrl_arrows_and_chars() {
        assert_eq!(encode_keystroke_to_pty("c", None, true, false), Some(vec![3]));
        assert_eq!(encode_keystroke_to_pty("d", None, true, false), Some(vec![4]));
        assert_eq!(encode_keystroke_to_pty("enter", None, false, false), Some(b"\r".to_vec()));
        assert_eq!(encode_keystroke_to_pty("up", None, false, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(
            encode_keystroke_to_pty("a", Some("a"), false, false),
            Some(b"a".to_vec())
        );
    }
}
