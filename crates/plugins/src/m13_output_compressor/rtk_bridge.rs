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
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(req.raw_output.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let output = tokio::time::timeout(
            Duration::from_millis(self.timeout_ms),
            child.wait_with_output(),
        )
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
