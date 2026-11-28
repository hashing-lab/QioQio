use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use tracing_subscriber::fmt::MakeWriter;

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
