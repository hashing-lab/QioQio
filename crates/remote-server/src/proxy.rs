//! Transient SSH Stdio Proxy (`qioqio-remote-server proxy`).
//!
//! Ensures the persistent background `serve` daemon is running, authenticates over local OS IPC
//! (Unix `0600` socket / Windows Named Pipe + token file), emits the Mux v2 magic sentinel and
//! 8-byte binary cleanliness probe on `stdout`, and bridges raw `stdin/stdout <-> local IPC`
//! bidirectionally. Dropping the SSH connection terminates only `proxy`, leaving `serve` alive.

use std::time::Duration;

use qioqio_daemon::{
    DaemonError, DaemonResult, RawIpcStream, RemoteServerPaths, connect_raw_ipc,
    ipc_client_authenticate, read_local_auth_token, spawn_detached_server, write_mux_preamble,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

/// Ensures the persistent server for `paths` is alive and returns an authenticated [`RawIpcStream`].
pub async fn connect_or_spawn_persistent_server(
    paths: &RemoteServerPaths,
    idle_timeout_secs: u64,
) -> DaemonResult<RawIpcStream> {
    if let Ok(stream) = try_connect_authenticated(paths).await {
        return Ok(stream);
    }

    let exe = std::env::current_exe().map_err(|e| {
        DaemonError::Backend(format!("failed to locate current qioqio-remote-server exe: {e}"))
    })?;
    let args = vec![
        "serve".to_owned(),
        "--instance".to_owned(),
        paths.instance_id.clone(),
        "--idle-timeout-secs".to_owned(),
        idle_timeout_secs.to_string(),
        "--enable-llm-tunnel".to_owned(),
    ];
    let _pid = spawn_detached_server(&exe, &args, &paths.log_file)?;

    for attempt in 0..80 {
        if let Ok(stream) = try_connect_authenticated(paths).await {
            return Ok(stream);
        }
        let sleep_ms = if attempt < 15 { 25 } else { 75 };
        tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
    }

    Err(DaemonError::Timeout(format!(
        "timed out waiting for persistent qioqio-remote-server '{}' to accept IPC (see {})",
        paths.instance_id,
        paths.log_file.display()
    )))
}

async fn try_connect_authenticated(paths: &RemoteServerPaths) -> DaemonResult<RawIpcStream> {
    let token = read_local_auth_token(&paths.token_file)?;
    let mut stream = connect_raw_ipc(&paths.ipc_endpoint).await?;
    ipc_client_authenticate(&mut stream, &token).await?;
    Ok(stream)
}

/// Runs the proxy over the current process's `stdin` and `stdout` pipes.
pub async fn run_stdio_proxy(
    instance_id: &str,
    nonce: &str,
    idle_timeout_secs: u64,
) -> DaemonResult<()> {
    let paths = RemoteServerPaths::resolve(instance_id)?;
    let ipc_stream = connect_or_spawn_persistent_server(&paths, idle_timeout_secs).await?;
    bridge_streams_with_preamble(tokio::io::stdin(), tokio::io::stdout(), ipc_stream, nonce).await
}

/// Emits the Mux v2 sentinel + binary cleanliness probe to `stdout`, then pumps bytes
/// bidirectionally between `(stdin, stdout)` and `ipc_stream` until either side closes.
pub async fn bridge_streams_with_preamble<R, W>(
    mut stdin: R,
    mut stdout: W,
    ipc_stream: RawIpcStream,
    nonce: &str,
) -> DaemonResult<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    write_mux_preamble(&mut stdout, nonce).await?;

    let (mut ipc_rd, mut ipc_wr) = tokio::io::split(ipc_stream);
    let in_to_ipc = async {
        let res = tokio::io::copy(&mut stdin, &mut ipc_wr).await;
        let _ = ipc_wr.shutdown().await;
        res
    };
    let ipc_to_out = async {
        let res = tokio::io::copy(&mut ipc_rd, &mut stdout).await;
        let _ = stdout.flush().await;
        res
    };

    tokio::select! {
        _ = in_to_ipc => {}
        _ = ipc_to_out => {}
    }
    Ok(())
}
