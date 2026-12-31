use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use super::types::{RtkBridge, RtkRewriteRequest};

#[derive(Clone, Debug)]
pub struct HostRtkBridge {
    pub binary: PathBuf,
    pub timeout_ms: u64,
}

impl Default for HostRtkBridge {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("rtk"),
            timeout_ms: 2_000,
        }
    }
}

impl HostRtkBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms.max(50);
        self
    }
}

#[async_trait]
impl RtkBridge for HostRtkBridge {
    async fn compress(&self, req: &RtkRewriteRequest) -> Option<String> {
        if req.raw_output.trim().is_empty() {
            return None;
        }
        let mut cmd = Command::new(&self.binary);
        cmd.arg("log")
            .env("RTK_TELEMETRY_DISABLED", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().ok()?;
        let stdin = child.stdin.take();
        let payload = req.raw_output.as_bytes();

        // Feed stdin concurrently with wait_with_output inside the timeout so >64 KiB payloads
        // or a stalled child cannot deadlock before the timeout guard activates.
        let io_fut = async {
            let write_fut = async {
                if let Some(mut s) = stdin {
                    let _ = s.write_all(payload).await;
                    let _ = s.shutdown().await;
                }
            };
            let (_, out_res) = tokio::join!(write_fut, child.wait_with_output());
            out_res
        };

        let output = tokio::time::timeout(Duration::from_millis(self.timeout_ms), io_fut)
            .await
            .ok()?
            .ok()?;

        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if stdout.is_empty() || stdout.len() >= req.raw_output.len() {
            return None;
        }
        Some(stdout)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn large_stdin_to_stalled_binary_times_out_instead_of_deadlocking() {
        let dir = tempfile::tempdir().unwrap();
        let fake_rtk = dir.path().join("fake-rtk.sh");
        std::fs::write(&fake_rtk, "#!/bin/sh\nsleep 10\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_rtk, std::fs::Permissions::from_mode(0o755)).unwrap();

        let bridge = HostRtkBridge::new()
            .with_binary(&fake_rtk)
            .with_timeout_ms(150);
        let req = RtkRewriteRequest {
            command: "cargo test".to_owned(),
            raw_output: "x".repeat(256 * 1024),
            exit_code: Some(0),
        };
        let started = Instant::now();
        let res = bridge.compress(&req).await;
        assert!(res.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "compress hung instead of timing out: {:?}",
            started.elapsed()
        );
    }
}
