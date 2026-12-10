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

use tokio::io::AsyncWriteExt;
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

/// Handles a single server-initiated `MuxChannelKind::LlmTunnel` stream on the local client by
/// connecting to the local loopback `qioqio-gateway` and pumping bytes bidirectionally.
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
