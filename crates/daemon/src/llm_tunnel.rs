//! Reverse `LlmTunnel` over Mux v2 (`MuxChannelKind::LlmTunnel`).
//!
//! Allows a remote `qioqio-remote-server` (and its spawned Harness workers) to route LLM API
//! calls back through the existing SSH Stdio Proxy Mux v2 connection to the user's local
//! `qioqio-gateway` loopback port — **zero `ssh -R` ports, zero API keys written to remote disk**.
//!
//! Security invariant (Fail-Closed):
//! - The local client side ONLY forwards `LlmTunnel` streams to an explicitly configured loopback
//!   address (`127.0.0.1` or `::1`), preventing a compromised remote host from pivoting to LAN
//!   or cloud metadata endpoints.

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::error::{DaemonError, DaemonResult};
use crate::mux::{MuxConnection, MuxStream};
use crate::remote_protocol::{MuxChannelKind, MuxOpenMetadata};

/// Fail-closed policy governing inbound `LlmTunnel` streams on the local Desktop/CLI client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LlmTunnelClientPolicy {
    local_gateway_addr: SocketAddr,
}

impl LlmTunnelClientPolicy {
    /// Creates a policy pointing exclusively at a local loopback `qioqio-gateway` address.
    /// Rejects any non-loopback IP to prevent SSRF / lateral movement from remote hosts.
    pub fn loopback_gateway(addr: SocketAddr) -> DaemonResult<Self> {
        if !addr.ip().is_loopback() {
            return Err(DaemonError::InsecureConfig(format!(
                "LlmTunnel refuses non-loopback local target '{addr}'; only 127.0.0.1 / ::1 allowed"
            )));
        }
        Ok(Self {
            local_gateway_addr: addr,
        })
    }

    #[must_use]
    pub const fn local_gateway_addr(&self) -> SocketAddr {
        self.local_gateway_addr
    }
}

const MAX_TUNNEL_HTTP_HEADER_BYTES: usize = 32 * 1024;

fn is_loopback_host_header(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower == "127.0.0.1"
        || lower.starts_with("127.0.0.1:")
        || lower == "localhost"
        || lower.starts_with("localhost:")
        || lower == "[::1]"
        || lower.starts_with("[::1]:")
}

/// Rewrites an HTTP/1.x request's loopback `Host` header (e.g. `Host: 127.0.0.1:<ephemeral>` from
/// the remote `RemoteLlmTunnelBridge`) to match the local Gateway's loopback authority so strict
/// anti-DNS-rebinding Host validation on `qioqiod` succeeds without weakening local security.
/// Also forces `Connection: close` on rewritten non-Upgrade requests so HTTP/1.1 keep-alive pools
/// open a fresh tunnel stream for subsequent requests.
#[must_use]
pub fn rewrite_http1_loopback_host_header(
    raw: &[u8],
    target_addr: SocketAddr,
) -> Option<Vec<u8>> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..header_end]).ok()?;
    let mut lines = head.split("\r\n");
    let req_line = lines.next()?;
    let is_http1 = req_line.contains(" HTTP/1.")
        && [
            "GET ", "POST ", "PUT ", "DELETE ", "PATCH ", "HEAD ", "OPTIONS ",
        ]
        .iter()
        .any(|m| req_line.starts_with(m));
    if !is_http1 {
        return None;
    }

    let mut out = String::with_capacity(head.len() + 48);
    out.push_str(req_line);
    out.push_str("\r\n");

    let mut saw_loopback_host = false;
    let mut is_upgrade = false;
    let mut headers: Vec<&str> = Vec::new();
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("upgrade") {
                is_upgrade = true;
            }
            if name.trim().eq_ignore_ascii_case("host") && is_loopback_host_header(val) {
                saw_loopback_host = true;
            }
        }
        headers.push(line);
    }

    if !saw_loopback_host {
        return None;
    }

    let mut wrote_connection = false;
    for line in headers {
        if let Some((name, val)) = line.split_once(':') {
            let trimmed_name = name.trim();
            if trimmed_name.eq_ignore_ascii_case("host") && is_loopback_host_header(val) {
                out.push_str("Host: ");
                out.push_str(&target_addr.to_string());
                out.push_str("\r\n");
                continue;
            }
            if !is_upgrade && trimmed_name.eq_ignore_ascii_case("connection") {
                out.push_str("Connection: close\r\n");
                wrote_connection = true;
                continue;
            }
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    if !is_upgrade && !wrote_connection {
        out.push_str("Connection: close\r\n");
    }
    out.push_str("\r\n");

    let mut rewritten = out.into_bytes();
    rewritten.extend_from_slice(&raw[header_end + 4..]);
    Some(rewritten)
}

/// Handles a single server-initiated `MuxChannelKind::LlmTunnel` stream on the local client by
/// connecting to the local loopback `qioqio-gateway`, rewriting the remote bridge's ephemeral
/// loopback `Host` header to `policy.local_gateway_addr`, and pumping bytes bidirectionally.
pub async fn serve_inbound_llm_tunnel_stream(
    stream: MuxStream,
    policy: &LlmTunnelClientPolicy,
) -> DaemonResult<()> {
    if stream.kind() != MuxChannelKind::LlmTunnel {
        return Err(DaemonError::Protocol(format!(
            "expected LlmTunnel stream, got {:?}",
            stream.kind()
        )));
    }
    let mut local_gw = TcpStream::connect(policy.local_gateway_addr).await?;
    let mut mux_io = stream.into_async_io();

    let mut head_buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 4096];
    loop {
        let n = mux_io.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        head_buf.extend_from_slice(&tmp[..n]);
        if head_buf.windows(4).any(|w| w == b"\r\n\r\n")
            || head_buf.len() >= MAX_TUNNEL_HTTP_HEADER_BYTES
        {
            break;
        }
        // Stop buffering immediately if the prefix cannot be an HTTP/1.x request method.
        if head_buf.len() >= 8
            && ![
                &b"GET "[..],
                &b"POST "[..],
                &b"PUT "[..],
                &b"DELETE "[..],
                &b"PATCH "[..],
                &b"HEAD "[..],
                &b"OPTIONS "[..],
            ]
            .iter()
            .any(|m| head_buf.starts_with(m))
        {
            break;
        }
    }

    if !head_buf.is_empty() {
        let initial = rewrite_http1_loopback_host_header(&head_buf, policy.local_gateway_addr)
            .unwrap_or(head_buf);
        local_gw.write_all(&initial).await?;
        local_gw.flush().await?;
    }

    let _ = tokio::io::copy_bidirectional(&mut mux_io, &mut local_gw).await;
    let _ = local_gw.shutdown().await;
    Ok(())
}

/// Remote-side loopback adapter exposing `http://127.0.0.1:<ephemeral>` exclusively to local
/// Harness workers on the remote host, forwarding every TCP connection over `MuxChannelKind::LlmTunnel`
/// back to the client's local `qioqio-gateway`.
pub struct RemoteLlmTunnelBridge {
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
}

impl RemoteLlmTunnelBridge {
    /// Binds an ephemeral loopback listener on the remote host and forwards accepted connections
    /// through `mux` as `MuxChannelKind::LlmTunnel` streams.
    pub async fn start(mux: MuxConnection) -> DaemonResult<Self> {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
        let local_addr = listener.local_addr()?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        tokio::spawn(async move {
            loop {
                if *shutdown_rx.borrow() || mux.is_closed() {
                    break;
                }
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((mut tcp, peer)) = accepted else { break };
                        if !peer.ip().is_loopback() {
                            continue;
                        }
                        let mux_clone = mux.clone();
                        tokio::spawn(async move {
                            let Ok(stream) = mux_clone
                                .open_stream(MuxChannelKind::LlmTunnel, MuxOpenMetadata::default())
                                .await
                            else {
                                return;
                            };
                            let mut mux_io = stream.into_async_io();
                            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut mux_io).await;
                            let _ = tcp.shutdown().await;
                        });
                    }
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self {
            local_addr,
            shutdown_tx,
        })
    }

    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}", self.local_addr)
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

impl Drop for RemoteLlmTunnelBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Spawns a background dispatcher on the local client side that services inbound
/// `MuxChannelKind::LlmTunnel` streams opened by the remote server.
pub fn spawn_local_llm_tunnel_dispatcher(
    mut incoming: crate::mux::MuxIncoming,
    policy: Arc<LlmTunnelClientPolicy>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(stream) = incoming.accept().await {
            if stream.kind() == MuxChannelKind::LlmTunnel {
                let pol = Arc::clone(&policy);
                tokio::spawn(async move {
                    if let Err(err) = serve_inbound_llm_tunnel_stream(stream, &pol).await {
                        tracing::debug!(error = %err, "LlmTunnel stream closed");
                    }
                });
            }
        }
    })
}
