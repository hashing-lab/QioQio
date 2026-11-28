pub mod controller;
pub mod history;
pub mod hitl;
pub mod plain;
pub mod slash;
pub mod tui;
pub mod tui_render;
pub mod tui_state;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_controller;
#[cfg(test)]
mod tests_history;
#[cfg(test)]
mod tests_plain;
#[cfg(test)]
mod tests_tui;

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use qioqio_profiles::CliOverrides;
use tracing_subscriber::fmt::MakeWriter;

use crate::commands::{ChatArgs, ChatUiMode};
pub use controller::{
    ControllerCommand, ControllerConfig, ControllerEvent, InteractiveSessionController,
    RunUiState, SessionMetrics, TranscriptEntry, TranscriptKind,
};
pub use hitl::{ChannelHitlApprover, HitlUiRequest};
pub use slash::{SlashCommand, SlashOutcome, execute_slash_command, parse_slash_command};

/// Resolved concrete UI mode after inspecting terminal capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedUiMode {
    Tui,
    Plain,
}

/// Resolves `--ui auto|tui|plain` using the current process's stdin/stdout TTY state.
pub fn resolve_ui_mode(mode: ChatUiMode) -> ResolvedUiMode {
    resolve_ui_mode_with(
        mode,
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
    )
}

/// Deterministic helper for resolving `--ui` from explicit TTY flags.
pub fn resolve_ui_mode_with(
    mode: ChatUiMode,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
) -> ResolvedUiMode {
    match mode {
        ChatUiMode::Tui => ResolvedUiMode::Tui,
        ChatUiMode::Plain => ResolvedUiMode::Plain,
        ChatUiMode::Auto => {
            if stdin_is_tty && stdout_is_tty {
                ResolvedUiMode::Tui
            } else {
                ResolvedUiMode::Plain
            }
        }
    }
}

/// Destination for `tracing_subscriber` output controlled by `SharedLogSink`.
#[derive(Clone, Debug)]
pub enum LogSinkTarget {
    Stderr,
    FileAndRing {
        file: Arc<Mutex<std::fs::File>>,
        ring: Arc<Mutex<VecDeque<String>>>,
        max_lines: usize,
    },
}

/// Switchable `MakeWriter` sink allowing TUI mode to redirect tracing away from stderr.
#[derive(Clone, Debug)]
pub struct SharedLogSink {
    target: Arc<RwLock<LogSinkTarget>>,
}

impl Default for SharedLogSink {
    fn default() -> Self {
        Self::stderr()
    }
}

impl SharedLogSink {
    pub fn stderr() -> Self {
        Self {
            target: Arc::new(RwLock::new(LogSinkTarget::Stderr)),
        }
    }

    /// Redirects tracing output to `log_path` and a bounded in-memory ring buffer until the
    /// returned `LogSinkGuard` is dropped.
    pub fn redirect_to_file(
        &self,
        log_path: &Path,
        max_lines: usize,
    ) -> io::Result<LogSinkGuard> {
        if let Some(parent) = log_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)?;
        let cap = max_lines.max(1);
        let ring = Arc::new(Mutex::new(VecDeque::with_capacity(cap)));
        let mut guard = self
            .target
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = LogSinkTarget::FileAndRing {
            file: Arc::new(Mutex::new(file)),
            ring: Arc::clone(&ring),
            max_lines: cap,
        };
        Ok(LogSinkGuard {
            sink: self.clone(),
            ring,
        })
    }

    pub fn current_is_stderr(&self) -> bool {
        let guard = self
            .target
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(*guard, LogSinkTarget::Stderr)
    }
}

/// RAII guard restoring `SharedLogSink` back to `Stderr` on drop.
pub struct LogSinkGuard {
    sink: SharedLogSink,
    ring: Arc<Mutex<VecDeque<String>>>,
}

impl LogSinkGuard {
    pub fn ring(&self) -> &Arc<Mutex<VecDeque<String>>> {
        &self.ring
    }
}

impl Drop for LogSinkGuard {
    fn drop(&mut self) {
        let mut guard = self
            .sink
            .target
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = LogSinkTarget::Stderr;
    }
}

/// Owned `'static` writer returned by `SharedLogSink::make_writer`.
pub enum SharedLogWriter {
    Stderr(io::Stderr),
    FileAndRing {
        file: Arc<Mutex<std::fs::File>>,
        ring: Arc<Mutex<VecDeque<String>>>,
        max_lines: usize,
        pending: Vec<u8>,
    },
}

impl SharedLogWriter {
    fn flush_pending(
        file: &Arc<Mutex<std::fs::File>>,
        ring: &Arc<Mutex<VecDeque<String>>>,
        max_lines: usize,
        pending: &mut Vec<u8>,
        flush_all: bool,
    ) -> io::Result<()> {
        let chunk = if flush_all {
            if pending.is_empty() {
                return Ok(());
            }
            std::mem::take(pending)
        } else {
            let Some(last_nl) = pending.iter().rposition(|&b| b == b'\n') else {
                return Ok(());
            };
            pending.drain(..=last_nl).collect::<Vec<u8>>()
        };

        let raw = String::from_utf8_lossy(&chunk);
        let cleaned = strip_ansi_csi(&raw);
        if cleaned.is_empty() {
            return Ok(());
        }

        {
            let mut file_guard = file
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            file_guard.write_all(cleaned.as_bytes())?;
            file_guard.flush()?;
        }

        if max_lines > 0 {
            let mut ring_guard = ring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for line in cleaned.lines() {
                while ring_guard.len() >= max_lines {
                    ring_guard.pop_front();
                }
                ring_guard.push_back(line.to_owned());
            }
        }

        Ok(())
    }
}

impl io::Write for SharedLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Stderr(stderr) => stderr.write(buf),
            Self::FileAndRing {
                file,
                ring,
                max_lines,
                pending,
            } => {
                pending.extend_from_slice(buf);
                Self::flush_pending(file, ring, *max_lines, pending, false)?;
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Stderr(stderr) => stderr.flush(),
            Self::FileAndRing {
                file,
                ring,
                max_lines,
                pending,
            } => {
                Self::flush_pending(file, ring, *max_lines, pending, true)?;
                let mut file_guard = file
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                file_guard.flush()
            }
        }
    }
}

impl Drop for SharedLogWriter {
    fn drop(&mut self) {
        if let Self::FileAndRing {
            file,
            ring,
            max_lines,
            pending,
        } = self
            && !pending.is_empty()
        {
            let _ = Self::flush_pending(file, ring, *max_lines, pending, true);
        }
    }
}

impl<'a> MakeWriter<'a> for SharedLogSink {
    type Writer = SharedLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        let guard = self
            .target
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*guard {
            LogSinkTarget::Stderr => SharedLogWriter::Stderr(io::stderr()),
            LogSinkTarget::FileAndRing {
                file,
                ring,
                max_lines,
            } => SharedLogWriter::FileAndRing {
                file: Arc::clone(file),
                ring: Arc::clone(ring),
                max_lines: *max_lines,
                pending: Vec::new(),
            },
        }
    }
}

/// Strips ANSI CSI (`ESC [ ... <final>`) and OSC (`ESC ] ... BEL/ST`) escape sequences
/// so `session.log` and the in-memory ring buffer stay plain UTF-8 text.
pub fn strip_ansi_csi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1B && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    i += 2;
                    while i < bytes.len() {
                        let b = bytes[i];
                        i += 1;
                        if (0x40..=0x7E).contains(&b) {
                            break;
                        }
                    }
                    continue;
                }
                b']' => {
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                _ => {}
            }
        }
        let ch = input[i..].chars().next().expect("valid UTF-8 char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_inside_git_repo(dir: &Path) -> bool {
    let start = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    start.ancestors().any(|anc| anc.join(".git").exists())
}

/// Interactive `qioqio-harness chat` entrypoint dispatching to `ratatui` TUI or `rustyline` REPL.
pub async fn run_chat(args: ChatArgs, log_sink: SharedLogSink) -> anyhow::Result<()> {
    if !args.workdir.exists() || !args.workdir.is_dir() {
        anyhow::bail!(
            "chat workdir '{}' does not exist or is not a directory",
            args.workdir.display()
        );
    }

    let resolved_ui = resolve_ui_mode(args.ui);
    if resolved_ui == ResolvedUiMode::Tui
        && (!io::stdin().is_terminal() || !io::stdout().is_terminal())
    {
        anyhow::bail!(
            "--ui tui requires interactive stdin and stdout TTYs; use --ui plain or --ui auto"
        );
    }

    let profiles_dir = crate::wiring::resolve_profiles_dir(args.profiles_dir.as_deref());
    let mut effective_overlays = crate::wiring::discover_auto_config_overlays(&args.workdir);
    effective_overlays.extend(args.profile_overlays.iter().cloned());
    let has_overlays = !effective_overlays.is_empty();
    let sandbox_override = args
        .sandbox
        .as_deref()
        .map(crate::wiring::parse_sandbox_kind_str)
        .transpose()?;
    let overrides = CliOverrides {
        model: args.model.clone(),
        provider: args.provider.clone(),
        sandbox: sandbox_override,
        disable_scaffolds: args.disable_scaffolds.then_some(true),
        ..CliOverrides::default()
    };
    let mut profile = crate::wiring::load_effective_profile(
        &profiles_dir,
        args.model_profile.as_deref(),
        Some(&args.profile),
        &effective_overlays,
        Some(&overrides),
    )?;
    crate::wiring::apply_env_profile_defaults(
        &mut profile,
        args.model_profile.is_some(),
        has_overlays,
        args.provider.is_some(),
        args.model.is_some(),
        args.sandbox.is_some(),
        args.mock_script.is_some() || crate::wiring::is_offline_env(),
    )?;

    let zero_config_default =
        args.profile == "software-dev" && effective_overlays.is_empty() && args.sandbox.is_none();
    if zero_config_default {
        if profile.sandbox.kind == qioqio_core::SandboxKind::GitWorktree
            && !is_inside_git_repo(&args.workdir)
        {
            profile.sandbox.kind = qioqio_core::SandboxKind::Local;
        }
        if !args.workdir.join("Cargo.toml").exists() {
            profile
                .plugins
                .config
                .m07_deterministic_verifier
                .stop_verify_commands
                .clear();
        }
    }

    let mut cfg = ControllerConfig::from_chat_args(&args, profile.clone());
    if zero_config_default {
        cfg.run_stop_without_writes = false;
    }
    let initial_prompt = cfg.initial_prompt.clone();
    let (controller, event_rx, hitl_rx) = InteractiveSessionController::spawn(cfg).await?;

    match resolved_ui {
        ResolvedUiMode::Tui => {
            let log_path = controller.session_dir().join("session.log");
            let log_guard = log_sink.redirect_to_file(&log_path, 512)?;
            tracing::info!(
                session_id = %controller.session_id(),
                profile = %profile.scenario.id,
                "starting interactive TUI session"
            );
            let res = tui::run_tui(
                controller.clone(),
                event_rx,
                hitl_rx,
                Arc::clone(log_guard.ring()),
                initial_prompt,
            )
            .await;
            let _ = controller.shutdown().await;
            tracing::info!(
                session_id = %controller.session_id(),
                "ended interactive TUI session"
            );
            drop(log_guard);
            res
        }
        ResolvedUiMode::Plain => {
            tracing::info!(
                session_id = %controller.session_id(),
                profile = %profile.scenario.id,
                "starting interactive plain REPL session"
            );
            let res =
                plain::run_plain(controller.clone(), event_rx, hitl_rx, initial_prompt).await;
            let _ = controller.shutdown().await;
            tracing::info!(
                session_id = %controller.session_id(),
                "ended interactive plain REPL session"
            );
            res
        }
    }
}

#[cfg(test)]
mod mod_tests {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static LOG_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn resolve_ui_mode_with_handles_auto_and_explicit_modes() {
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Auto, true, true),
            ResolvedUiMode::Tui
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Auto, true, false),
            ResolvedUiMode::Plain
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Auto, false, true),
            ResolvedUiMode::Plain
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Auto, false, false),
            ResolvedUiMode::Plain
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Tui, false, false),
            ResolvedUiMode::Tui
        );
        assert_eq!(
            resolve_ui_mode_with(ChatUiMode::Plain, true, true),
            ResolvedUiMode::Plain
        );
    }

    #[test]
    fn shared_log_sink_redirects_strips_ansi_and_restores_stderr_on_drop() {
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let seq = LOG_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = CleanDir(std::env::temp_dir().join(format!(
            "qioqio_log_sink_{}_{seq}",
            std::process::id()
        )));
        std::fs::create_dir_all(&dir.0).expect("create temp dir");
        let log_path = dir.0.join("nested/session.log");

        let sink = SharedLogSink::default();
        assert!(sink.current_is_stderr());

        {
            let guard = sink
                .redirect_to_file(&log_path, 2)
                .expect("redirect log sink to file");
            assert!(!sink.current_is_stderr());

            {
                let mut w = sink.make_writer();
                w.write_all(b"\x1b[32mINFO\x1b[0m line one\n")
                    .expect("write line 1");
                w.write_all(b"\x1b[1;33mWARN\x1b[0m line two\n")
                    .expect("write line 2");
                w.write_all(b"\x1b[31mERR\x1b[0m line three")
                    .expect("write partial line 3");
                w.flush().expect("flush writer");
            }

            let file_contents = std::fs::read_to_string(&log_path).expect("read session.log");
            assert_eq!(
                file_contents,
                "INFO line one\nWARN line two\nERR line three"
            );
            assert!(!file_contents.contains('\x1b'));

            let ring_lines: Vec<String> = guard
                .ring()
                .lock()
                .expect("lock ring")
                .iter()
                .cloned()
                .collect();
            assert_eq!(ring_lines, vec!["WARN line two", "ERR line three"]);
        }

        assert!(sink.current_is_stderr(), "LogSinkGuard drop must restore Stderr");
    }
}
