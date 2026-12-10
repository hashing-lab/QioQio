//! Cross-platform raw local IPC (Unix `0600` socket / Windows Named Pipe), zero-`unsafe`
//! local authentication token handshake, detached background server spawning, and LRU version
//! directory cleanup for `qioqio-remote-server`.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::task::{Context, Poll};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use uuid::Uuid;

use crate::error::{DaemonError, DaemonResult};
#[cfg(windows)]
use crate::ipc::format_windows_pipe_name;
use crate::ipc::{IpcEndpoint, sanitize_identifier};
use crate::protocol::constant_time_eq;

const IPC_AUTH_PREFIX: &str = "QIOQIO_IPC_AUTH_V1 ";
const IPC_AUTH_OK: &[u8] = b"OK\n";

/// Canonical filesystem and local IPC paths for a `qioqio-remote-server` instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteServerPaths {
    pub instance_id: String,
    pub base_dir: PathBuf,
    pub server_root_dir: PathBuf,
    pub run_dir: PathBuf,
    pub log_dir: PathBuf,
    pub ipc_endpoint: IpcEndpoint,
    pub token_file: PathBuf,
    pub pid_file: PathBuf,
    pub log_file: PathBuf,
}

impl RemoteServerPaths {
    /// Resolves OS-appropriate paths for `instance_id` (e.g. `"default"`).
    ///
    /// - Unix (Linux / macOS): `$QIOQIO_HOME` -> `$HOME/.qioqio` -> `<temp>/qioqio`
    /// - Windows: `%QIOQIO_HOME%` -> `%LOCALAPPDATA%\qioqio` -> `%USERPROFILE%\.qioqio` -> `<temp>\qioqio`
    pub fn resolve(instance_id: &str) -> DaemonResult<Self> {
        let qioqio_home = std::env::var("QIOQIO_HOME").ok();
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .ok();
        let local_app_data = std::env::var("LOCALAPPDATA").ok();
        let username = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .unwrap_or_else(|_| "user".to_owned());
        Self::resolve_with_env(
            instance_id,
            qioqio_home.as_deref(),
            home.as_deref(),
            local_app_data.as_deref(),
            &username,
        )
    }

    /// Deterministic resolver accepting explicit environment values (useful for tests).
    pub fn resolve_with_env(
        instance_id: &str,
        qioqio_home: Option<&str>,
        home: Option<&str>,
        local_app_data: Option<&str>,
        username: &str,
    ) -> DaemonResult<Self> {
        let safe_id = sanitize_identifier(instance_id)?;
        let base_dir = if let Some(dir) = qioqio_home.map(str::trim).filter(|s| !s.is_empty()) {
            PathBuf::from(dir)
        } else if cfg!(windows) {
            if let Some(lad) = local_app_data.map(str::trim).filter(|s| !s.is_empty()) {
                PathBuf::from(lad).join("qioqio")
            } else if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
                PathBuf::from(h).join(".qioqio")
            } else {
                std::env::temp_dir().join("qioqio")
            }
        } else if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
            PathBuf::from(h).join(".qioqio")
        } else {
            std::env::temp_dir().join("qioqio")
        };

        let server_root_dir = base_dir.join("server");
        let run_dir = base_dir.join("run");
        let log_dir = base_dir.join("logs");

        #[cfg(unix)]
        let ipc_endpoint = {
            let _ = username;
            IpcEndpoint::UnixSocket(run_dir.join(format!("remote-server-{safe_id}.sock")))
        };
        #[cfg(windows)]
        let ipc_endpoint = {
            let pipe = format_windows_pipe_name(username, &format!("remote-{safe_id}"))?;
            IpcEndpoint::NamedPipe(pipe)
        };

        Ok(Self {
            token_file: run_dir.join(format!("remote-server-{safe_id}.key")),
            pid_file: run_dir.join(format!("remote-server-{safe_id}.pid")),
            log_file: log_dir.join(format!("remote-server-{safe_id}.log")),
            instance_id: safe_id,
            base_dir,
            server_root_dir,
            run_dir,
            log_dir,
            ipc_endpoint,
        })
    }
}

/// Generates a fresh 256-bit hex local authentication token and writes it atomically (`0600` on Unix).
pub fn write_local_auth_token(token_file: &Path) -> DaemonResult<String> {
    if let Some(parent) = token_file.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let tmp = token_file.with_extension(format!("key.tmp.{}", std::process::id()));
    fs::write(&tmp, format!("{token}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, token_file)?;
    Ok(token)
}

/// Reads the persisted local authentication token from `token_file`.
pub fn read_local_auth_token(token_file: &Path) -> DaemonResult<String> {
    let raw = fs::read_to_string(token_file)?;
    let trimmed = raw.trim().to_owned();
    if trimmed.len() < 32 {
        return Err(DaemonError::Unauthorized(
            "local IPC auth token file is empty or malformed".to_owned(),
        ));
    }
    Ok(trimmed)
}

/// Performs the client half of the local IPC token handshake before switching to raw Mux v2 bytes.
pub async fn ipc_client_authenticate<S>(stream: &mut S, token: &str) -> DaemonResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let line = format!("{IPC_AUTH_PREFIX}{token}\n");
    stream.write_all(line.as_bytes()).await?;
    stream.flush().await?;

    let mut resp = [0u8; 3];
    tokio::io::AsyncReadExt::read_exact(stream, &mut resp)
        .await
        .map_err(|_| DaemonError::Unauthorized("local IPC server rejected auth handshake".to_owned()))?;
    if resp != *IPC_AUTH_OK {
        return Err(DaemonError::Unauthorized(
            "local IPC server returned non-OK auth response".to_owned(),
        ));
    }
    Ok(())
}

/// Performs the server half of the local IPC token handshake, returning a buffered reader + writer
/// positioned immediately after the handshake line.
pub async fn ipc_server_authenticate<S>(
    stream: S,
    expected_token: &str,
) -> DaemonResult<BufReader<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 || line.len() > 512 {
        return Err(DaemonError::Unauthorized(
            "missing or oversized local IPC auth line".to_owned(),
        ));
    }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let Some(provided) = trimmed.strip_prefix(IPC_AUTH_PREFIX) else {
        return Err(DaemonError::Unauthorized(
            "invalid local IPC auth prefix".to_owned(),
        ));
    };
    if !constant_time_eq(expected_token.as_bytes(), provided.as_bytes()) {
        return Err(DaemonError::Unauthorized(
            "local IPC auth token mismatch".to_owned(),
        ));
    }
    reader.get_mut().write_all(IPC_AUTH_OK).await?;
    reader.get_mut().flush().await?;
    Ok(reader)
}

/// Cross-platform async raw byte stream backed by Unix socket or Windows named pipe.
pub enum RawIpcStream {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    WindowsClient(tokio::net::windows::named_pipe::NamedPipeClient),
    #[cfg(windows)]
    WindowsServer(tokio::net::windows::named_pipe::NamedPipeServer),
}

impl AsyncRead for RawIpcStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_read(cx, buf),
            #[cfg(windows)]
            Self::WindowsClient(s) => Pin::new(s).poll_read(cx, buf),
            #[cfg(windows)]
            Self::WindowsServer(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for RawIpcStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_write(cx, buf),
            #[cfg(windows)]
            Self::WindowsClient(s) => Pin::new(s).poll_write(cx, buf),
            #[cfg(windows)]
            Self::WindowsServer(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_flush(cx),
            #[cfg(windows)]
            Self::WindowsClient(s) => Pin::new(s).poll_flush(cx),
            #[cfg(windows)]
            Self::WindowsServer(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(unix)]
            Self::Unix(s) => Pin::new(s).poll_shutdown(cx),
            #[cfg(windows)]
            Self::WindowsClient(s) => Pin::new(s).poll_shutdown(cx),
            #[cfg(windows)]
            Self::WindowsServer(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// Cross-platform raw IPC listener for `qioqio-remote-server serve`.
pub struct RawIpcListener {
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
    #[cfg(windows)]
    pipe_name: String,
    #[cfg(windows)]
    server: tokio::net::windows::named_pipe::NamedPipeServer,
}

impl RawIpcListener {
    /// Binds a local OS-native raw byte IPC listener (Unix `0600` socket or Windows Named Pipe).
    pub async fn bind(endpoint: &IpcEndpoint) -> DaemonResult<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, PermissionsExt};
            let IpcEndpoint::UnixSocket(path) = endpoint;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
            if let Ok(meta) = fs::symlink_metadata(path) {
                if !meta.file_type().is_socket() {
                    return Err(DaemonError::InvalidTarget(format!(
                        "refusing to overwrite non-socket path '{}'",
                        path.display()
                    )));
                }
                match tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    tokio::net::UnixStream::connect(path),
                )
                .await
                {
                    Ok(Ok(_)) => {
                        return Err(DaemonError::AddressInUse(format!(
                            "remote server socket '{}' is already actively owned",
                            path.display()
                        )));
                    }
                    _ => {
                        let _ = fs::remove_file(path);
                    }
                }
            }
            let listener = tokio::net::UnixListener::bind(path)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            Ok(Self {
                path: path.clone(),
                listener,
            })
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            let IpcEndpoint::NamedPipe(pipe_name) = endpoint;
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(pipe_name)?;
            Ok(Self {
                pipe_name: pipe_name.clone(),
                server,
            })
        }
    }

    /// Accepts the next inbound local raw byte stream.
    pub async fn accept(&mut self) -> DaemonResult<RawIpcStream> {
        #[cfg(unix)]
        {
            let (stream, _) = self.listener.accept().await?;
            Ok(RawIpcStream::Unix(stream))
        }
        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            self.server.connect().await?;
            let next = ServerOptions::new()
                .first_pipe_instance(false)
                .reject_remote_clients(true)
                .create(&self.pipe_name)?;
            let connected = std::mem::replace(&mut self.server, next);
            Ok(RawIpcStream::WindowsServer(connected))
        }
    }
}

#[cfg(unix)]
impl Drop for RawIpcListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Connects to a running local `RawIpcListener`.
pub async fn connect_raw_ipc(endpoint: &IpcEndpoint) -> DaemonResult<RawIpcStream> {
    #[cfg(unix)]
    {
        let IpcEndpoint::UnixSocket(path) = endpoint;
        let stream = tokio::net::UnixStream::connect(path).await?;
        Ok(RawIpcStream::Unix(stream))
    }
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        const ERROR_PIPE_BUSY: i32 = 231;
        let IpcEndpoint::NamedPipe(pipe_name) = endpoint;
        for _ in 0..40 {
            match ClientOptions::new().open(pipe_name) {
                Ok(client) => return Ok(RawIpcStream::WindowsClient(client)),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                Err(e) => return Err(DaemonError::Io(e)),
            }
        }
        Err(DaemonError::Timeout(format!(
            "timed out waiting for Windows named pipe '{pipe_name}'"
        )))
    }
}

/// Spawns a persistent detached background `qioqio-remote-server` process using zero `unsafe` code.
///
/// - Unix: puts child in its own process group (`process_group(0)`) with null stdin/stdout and
///   stderr redirected to `log_file` so SSH disconnect does not send `SIGHUP` to it.
/// - Windows: uses `CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS`
///   to survive OpenSSH Job Object teardown, falling back cleanly if Job policy forbids breakaway.
pub fn spawn_detached_server(
    exe_path: &Path,
    args: &[String],
    log_file: &Path,
) -> DaemonResult<u32> {
    if let Some(parent) = log_file.parent() {
        fs::create_dir_all(parent)?;
    }
    let stderr_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file)?;

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new(exe_path);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .process_group(0);
        let child = cmd.spawn()?;
        Ok(child.id())
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

        let mut cmd = Command::new(exe_path);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Ok(child) => Ok(child.id()),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                // Some hardened Windows Job Objects forbid CREATE_BREAKAWAY_FROM_JOB.
                let stderr_retry = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log_file)?;
                let mut fallback = Command::new(exe_path);
                fallback
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::from(stderr_retry))
                    .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
                let child = fallback.spawn()?;
                Ok(child.id())
            }
            Err(err) => Err(DaemonError::Io(err)),
        }
    }
}

/// Removes stale versioned server directories under `server_root_dir`, preserving `keep_dir_name`
/// and the `max_keep` most recently modified sibling directories. Locked directories (e.g. a
/// running Windows `.exe`) are silently skipped.
pub fn cleanup_old_server_versions(
    server_root_dir: &Path,
    keep_dir_name: Option<&str>,
    max_keep: usize,
) -> usize {
    let Ok(read_dir) = fs::read_dir(server_root_dir) else {
        return 0;
    };
    let mut dirs: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        if keep_dir_name.is_some_and(|keep| keep == name_str) {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        dirs.push((path, mtime));
    }
    dirs.sort_by_key(|a| std::cmp::Reverse(a.1));

    let keep_others = if keep_dir_name.is_some() {
        max_keep.saturating_sub(1)
    } else {
        max_keep
    };
    let mut removed = 0;
    for (old_dir, _) in dirs.into_iter().skip(keep_others) {
        if fs::remove_dir_all(&old_dir).is_ok() {
            removed += 1;
        }
    }
    removed
}
