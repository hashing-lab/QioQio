use std::path::PathBuf;

use crate::error::{DaemonError, DaemonResult};

/// Validates and normalizes a session ID or username segment for local socket/pipe naming.
pub fn sanitize_identifier(raw: &str) -> DaemonResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(DaemonError::InvalidTarget(format!(
            "invalid IPC identifier '{raw}'"
        )));
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push('_');
        } else {
            return Err(DaemonError::InvalidTarget(format!(
                "unsupported character '{ch}' in IPC identifier '{raw}'"
            )));
        }
    }
    if out.is_empty() || out == "." || out == ".." {
        return Err(DaemonError::InvalidTarget(format!(
            "invalid IPC identifier '{raw}'"
        )));
    }
    Ok(out)
}

/// Resolves the Unix domain socket path using explicit environment overrides when provided.
///
/// Priority: `$QIOQIO_HOME/run/<session_id>.sock` -> `$HOME/.qioqio/run/<session_id>.sock` ->
/// `<temp_dir>/qioqio/run/<session_id>.sock`.
pub fn resolve_unix_socket_path(
    session_id: &str,
    qioqio_home: Option<&str>,
    home: Option<&str>,
) -> DaemonResult<PathBuf> {
    let safe_id = sanitize_identifier(session_id)?;
    let base = if let Some(dir) = qioqio_home.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(dir)
    } else if let Some(dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(dir).join(".qioqio")
    } else {
        std::env::temp_dir().join("qioqio")
    };
    Ok(base.join("run").join(format!("{safe_id}.sock")))
}

/// Formats a Windows named pipe path `\\.\pipe\qioqio-<username>-<session_id>`.
pub fn format_windows_pipe_name(username: &str, session_id: &str) -> DaemonResult<String> {
    let safe_user = sanitize_identifier(username)?;
    let safe_session = sanitize_identifier(session_id)?;
    Ok(format!(r"\\.\pipe\qioqio-{safe_user}-{safe_session}"))
}

/// Cross-platform local IPC endpoint descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcEndpoint {
    #[cfg(unix)]
    UnixSocket(PathBuf),
    #[cfg(windows)]
    NamedPipe(String),
}

impl IpcEndpoint {
    /// Resolves the default OS-native local IPC endpoint for `session_id`.
    pub fn default_for_session(session_id: &str) -> DaemonResult<Self> {
        #[cfg(unix)]
        {
            let qioqio_home = std::env::var("QIOQIO_HOME").ok();
            let home = std::env::var("HOME").ok();
            let path =
                resolve_unix_socket_path(session_id, qioqio_home.as_deref(), home.as_deref())?;
            Ok(Self::UnixSocket(path))
        }
        #[cfg(windows)]
        {
            let username = std::env::var("USERNAME")
                .or_else(|_| std::env::var("USER"))
                .unwrap_or_else(|_| "user".to_owned());
            let pipe = format_windows_pipe_name(&username, session_id)?;
            Ok(Self::NamedPipe(pipe))
        }
    }

    /// Formats this endpoint as a portable local target string (socket path on Unix, pipe name on Windows).
    #[must_use]
    pub fn to_target_string(&self) -> String {
        match self {
            #[cfg(unix)]
            Self::UnixSocket(path) => path.display().to_string(),
            #[cfg(windows)]
            Self::NamedPipe(name) => name.clone(),
        }
    }

    /// Parses a local target string back into an OS-native [`IpcEndpoint`].
    #[must_use]
    pub fn from_target_string(raw: &str) -> Self {
        #[cfg(unix)]
        {
            Self::UnixSocket(PathBuf::from(raw))
        }
        #[cfg(windows)]
        {
            Self::NamedPipe(raw.to_owned())
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::fs;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::net::{UnixListener, UnixStream};

    use crate::error::{DaemonError, DaemonResult};
    use crate::server::{DaemonSessionHost, serve_connection};

    use super::IpcEndpoint;

    /// Bound Unix domain socket listener with `0600` permissions and stale-socket cleanup.
    pub struct IpcListener {
        path: PathBuf,
        listener: UnixListener,
    }

    impl IpcListener {
        /// Binds the local Unix socket, probing and cleaning up any stale `.sock` file.
        pub async fn bind(endpoint: &IpcEndpoint) -> DaemonResult<Self> {
            let IpcEndpoint::UnixSocket(path) = endpoint;
            bind_unix_socket(path).await
        }

        /// Returns the bound filesystem socket path.
        pub fn socket_path(&self) -> &Path {
            &self.path
        }

        /// Accepts incoming IPC connections until the host triggers shutdown.
        pub async fn serve(self, host: Arc<DaemonSessionHost>) -> DaemonResult<()> {
            let mut shutdown_rx = host.subscribe_shutdown();
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                tokio::select! {
                    accepted = self.listener.accept() => {
                        let (stream, _) = accepted?;
                        let conn_host = Arc::clone(&host);
                        tokio::spawn(async move {
                            let (rd, wr) = stream.into_split();
                            if let Err(err) = serve_connection(conn_host, rd, wr).await {
                                tracing::debug!(error = %err, "unix ipc client disconnected");
                            }
                        });
                    }
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
            Ok(())
        }
    }

    impl Drop for IpcListener {
        fn drop(&mut self) {
            if let Ok(meta) = fs::symlink_metadata(&self.path)
                && meta.file_type().is_socket()
            {
                let _ = fs::remove_file(&self.path);
            }
        }
    }

    async fn bind_unix_socket(path: &Path) -> DaemonResult<IpcListener> {
        let parent = path.parent().ok_or_else(|| {
            DaemonError::InvalidTarget(format!(
                "socket path '{}' has no parent directory",
                path.display()
            ))
        })?;
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;

        if let Ok(meta) = fs::symlink_metadata(path) {
            if !meta.file_type().is_socket() {
                return Err(DaemonError::InvalidTarget(format!(
                    "refusing to remove non-socket path '{}'",
                    path.display()
                )));
            }
            let probe = tokio::time::timeout(
                Duration::from_millis(150),
                UnixStream::connect(path),
            )
            .await;
            if matches!(probe, Ok(Ok(_))) {
                return Err(DaemonError::AddressInUse(format!(
                    "active daemon already listening at '{}'",
                    path.display()
                )));
            }
            fs::remove_file(path)?;
        }

        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let mode = fs::symlink_metadata(path)?.permissions().mode() & 0o777;
        if mode != 0o600 {
            let _ = fs::remove_file(path);
            return Err(DaemonError::InsecureConfig(format!(
                "failed to enforce 0600 permissions on '{}' (got {mode:04o})",
                path.display()
            )));
        }

        Ok(IpcListener {
            path: path.to_path_buf(),
            listener,
        })
    }

    /// Connects as a client to a local Unix domain socket daemon.
    pub async fn connect_ipc(endpoint: &IpcEndpoint) -> DaemonResult<UnixStream> {
        let IpcEndpoint::UnixSocket(path) = endpoint;
        Ok(UnixStream::connect(path).await?)
    }
}

#[cfg(windows)]
mod platform {
    use std::sync::Arc;
    use std::time::Duration;

    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };

    use crate::error::DaemonResult;
    use crate::server::{DaemonSessionHost, serve_connection};

    use super::IpcEndpoint;

    const ERROR_PIPE_BUSY: i32 = 231;

    /// Bound Windows Named Pipe listener restricted to local clients (`reject_remote_clients(true)`).
    pub struct IpcListener {
        pipe_name: String,
        server: NamedPipeServer,
    }

    impl IpcListener {
        /// Creates the first named pipe instance rejecting remote network clients.
        pub async fn bind(endpoint: &IpcEndpoint) -> DaemonResult<Self> {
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

        /// Returns the bound Windows named pipe path.
        pub fn pipe_name(&self) -> &str {
            &self.pipe_name
        }

        /// Accepts incoming named pipe clients until the host triggers shutdown.
        pub async fn serve(mut self, host: Arc<DaemonSessionHost>) -> DaemonResult<()> {
            let mut shutdown_rx = host.subscribe_shutdown();
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                tokio::select! {
                    connected = self.server.connect() => {
                        connected?;
                        let active = self.server;
                        self.server = ServerOptions::new()
                            .first_pipe_instance(false)
                            .reject_remote_clients(true)
                            .create(&self.pipe_name)?;
                        let conn_host = Arc::clone(&host);
                        tokio::spawn(async move {
                            let (rd, wr) = tokio::io::split(active);
                            if let Err(err) = serve_connection(conn_host, rd, wr).await {
                                tracing::debug!(error = %err, "windows named pipe client disconnected");
                            }
                        });
                    }
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
            Ok(())
        }
    }

    /// Connects as a client to a local Windows named pipe daemon.
    pub async fn connect_ipc(endpoint: &IpcEndpoint) -> DaemonResult<NamedPipeClient> {
        let IpcEndpoint::NamedPipe(pipe_name) = endpoint;
        loop {
            match ClientOptions::new().open(pipe_name) {
                Ok(client) => return Ok(client),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

pub use platform::{IpcListener, connect_ipc};
