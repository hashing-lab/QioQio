//! Safe subprocess process-group isolation and bounded blocking command execution
//! shared by live turn runners, compaction, doctor, and ACP capability probes.

use std::io::Read as _;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::CommandExt as _;

#[derive(Debug)]
pub(super) enum BoundedCommandError {
    Spawn(std::io::Error),
    Io(std::io::Error),
    TimedOut(Duration),
}

pub(super) fn configure_process_group_std(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

pub(super) fn configure_process_group_tokio(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Force-terminates an entire Unix process group (`-pgid`) using safe `kill(1)`.
pub(super) fn kill_process_group_force(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.filter(|&p| p > 1) {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// RAII guard that force-terminates a spawned child's Unix process group on drop unless disarmed.
pub(super) struct ProcessGroupGuard {
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    #[must_use]
    pub(super) fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    pub(super) fn kill_now(&self) {
        kill_process_group_force(self.pid);
    }

    pub(super) fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        kill_process_group_force(self.pid);
    }
}

/// Aborts a spawned Tokio helper task if the enclosing future returns early or is cancelled.
pub(super) struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> AbortOnDrop<T> {
    #[must_use]
    pub(super) fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self(Some(handle))
    }

    pub(super) fn into_inner(mut self) -> tokio::task::JoinHandle<T> {
        self.0.take().expect("AbortOnDrop handle already taken")
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Runs `cmd` with null stdin, concurrent stdout/stderr draining, Unix process-group isolation,
/// and a hard wall-clock `timeout`. On timeout, reaps the entire process group before returning.
pub(super) fn run_command_output_bounded(
    cmd: &mut std::process::Command,
    timeout: Duration,
) -> Result<Output, BoundedCommandError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_group_std(cmd);

    let mut child = cmd.spawn().map_err(BoundedCommandError::Spawn)?;
    let mut pgid_guard = ProcessGroupGuard::new(Some(child.id()));

    let stdout_handle = child.stdout.take().map(|mut reader| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut reader| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    pgid_guard.kill_now();
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(BoundedCommandError::TimedOut(timeout));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                pgid_guard.kill_now();
                let _ = child.kill();
                let _ = child.wait();
                break Err(BoundedCommandError::Io(err));
            }
        }
    };
    pgid_guard.disarm();

    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    status.map(|status| Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn bounded_command_drains_large_stdout_and_stderr_without_deadlock() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'a'; \
             dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'b' >&2",
        ]);
        let out = run_command_output_bounded(&mut cmd, Duration::from_secs(5))
            .expect("large dual-stream output should not deadlock");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 128 * 1024);
        assert_eq!(out.stderr.len(), 128 * 1024);
    }

    #[test]
    fn bounded_command_timeout_reaps_process_group_descendants() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("child.pid");
        let script = format!(
            "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > \"{}\"; wait",
            pid_file.display()
        );
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", &script]);
        let err = run_command_output_bounded(&mut cmd, Duration::from_millis(300))
            .expect_err("hung command should time out");
        assert!(matches!(err, BoundedCommandError::TimedOut(_)));

        let raw = std::fs::read_to_string(&pid_file).unwrap_or_default();
        if let Ok(grandchild_pid) = raw.trim().parse::<u32>() {
            let mut still_alive = true;
            for _ in 0..20 {
                let alive = std::process::Command::new("kill")
                    .args(["-0", &grandchild_pid.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if !alive {
                    still_alive = false;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(
                !still_alive,
                "descendant pid {grandchild_pid} should be reaped on timeout"
            );
        }
    }
}
