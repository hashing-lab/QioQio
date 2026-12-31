use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use url::Url;

use crate::error::{DaemonError, DaemonResult};
use crate::server::{DaemonSessionHost, serve_connection};

/// Parsed `ssh://[user@]host[:port]/path` remote daemon target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTarget {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub workdir: String,
}

impl SshTarget {
    /// Parses and validates an `ssh://` target URI, blocking OpenSSH option injection.
    pub fn parse(uri: &str) -> DaemonResult<Self> {
        let parsed = Url::parse(uri)
            .map_err(|e| DaemonError::InvalidTarget(format!("invalid ssh URI '{uri}': {e}")))?;
        if parsed.scheme() != "ssh" {
            return Err(DaemonError::Unsupported(format!(
                "expected ssh:// scheme, got '{}'",
                parsed.scheme()
            )));
        }

        let host = parsed
            .host_str()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .ok_or_else(|| DaemonError::InvalidTarget("ssh URI missing host".to_owned()))?
            .to_owned();
        if host.starts_with('-') || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(DaemonError::InvalidTarget(format!(
                "unsafe ssh host '{host}'"
            )));
        }

        let user = if parsed.username().is_empty() {
            None
        } else {
            let u = parsed.username().to_owned();
            if u.starts_with('-') || u.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(DaemonError::InvalidTarget(format!(
                    "unsafe ssh username '{u}'"
                )));
            }
            Some(u)
        };

        let raw_path = parsed.path();
        if raw_path.is_empty() || raw_path == "/" {
            return Err(DaemonError::InvalidTarget(
                "ssh URI must include a remote workdir path".to_owned(),
            ));
        }
        if raw_path.chars().any(char::is_control) {
            return Err(DaemonError::InvalidTarget(
                "ssh URI path contains control characters".to_owned(),
            ));
        }
        let workdir = if let Some(rest) = raw_path.strip_prefix("/~/") {
            format!("~/{rest}")
        } else if raw_path == "/~" {
            "~".to_owned()
        } else {
            raw_path.to_owned()
        };

        Ok(Self {
            user,
            host,
            port: parsed.port(),
            workdir,
        })
    }

    /// Formats the `[user@]host` destination string passed to `ssh`.
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
    }
}

/// Configuration for spawning an OpenSSH stdio tunnel client process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTunnelConfig {
    pub ssh_binary: PathBuf,
    pub remote_binary: String,
    pub extra_ssh_args: Vec<String>,
}

impl Default for SshTunnelConfig {
    fn default() -> Self {
        Self {
            ssh_binary: PathBuf::from("ssh"),
            remote_binary: "qioqio-harness".to_owned(),
            extra_ssh_args: Vec::new(),
        }
    }
}

/// POSIX shell-safe single-argument quoting for remote SSH command strings.
pub fn posix_shell_quote(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Builds the non-PTY binary-clean `ssh` CLI argument vector for [`SshTarget`].
pub fn build_ssh_args(target: &SshTarget, config: &SshTunnelConfig) -> Vec<String> {
    let mut args = vec![
        "-T".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ServerAliveInterval=30".to_owned(),
        "-o".to_owned(),
        "ServerAliveCountMax=3".to_owned(),
    ];
    if let Some(port) = target.port {
        args.push("-p".to_owned());
        args.push(port.to_string());
    }
    args.extend(config.extra_ssh_args.iter().cloned());
    args.push(target.destination());
    args.push(format!(
        "{} daemon --stdio --workdir {}",
        posix_shell_quote(&config.remote_binary),
        posix_shell_quote(&target.workdir),
    ));
    args
}

/// Active child `ssh` process exposing piped stdio streams for NDJSON framing.
pub struct SshTunnelProcess {
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
}

impl SshTunnelProcess {
    /// Spawns `ssh` with `-T -o BatchMode=yes` and piped stdin/stdout.
    pub fn spawn(target: &SshTarget, config: &SshTunnelConfig) -> DaemonResult<Self> {
        let args = build_ssh_args(target, config);
        let rt_handle = tokio::runtime::Handle::try_current().ok();
        let mut cmd = Command::new(&config.ssh_binary);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if rt_handle.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            DaemonError::Io(std::io::Error::new(
                e.kind(),
                format!(
                    "failed to spawn ssh tunnel '{}': {e}",
                    config.ssh_binary.display()
                ),
            ))
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DaemonError::Backend("ssh child missing piped stdin".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DaemonError::Backend("ssh child missing piped stdout".to_owned()))?;
        // Drain stderr continuously so verbose remote logs/warnings never fill the 64 KiB OS pipe
        // buffer and deadlock the SSH stdio tunnel.
        if let (Some(handle), Some(stderr)) = (rt_handle, child.stderr.take()) {
            let dest = target.destination();
            handle.spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(ssh_target = %dest, stream = "stderr", "{line}");
                }
            });
        }

        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }
}

/// Serves a single daemon session over arbitrary stdio-style async streams, tolerating mixed
/// `\r\n` and `\n` line endings for macOS/Linux/Windows cross-OS compatibility.
pub async fn serve_stdio<R, W>(
    host: Arc<DaemonSessionHost>,
    stdin: R,
    stdout: W,
) -> DaemonResult<()>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    serve_connection(host, stdin, stdout).await
}

/// Serves a daemon session directly over the current process's stdin/stdout pipes.
pub async fn serve_process_stdio(host: Arc<DaemonSessionHost>) -> DaemonResult<()> {
    serve_stdio(host, tokio::io::stdin(), tokio::io::stdout()).await
}
