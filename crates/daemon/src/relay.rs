//! Stateless Zero-Knowledge E2EE WebSocket Relay (`qioqio-relay`) and encrypted peer bridge.
//!
//! Security property:
//! - The Relay forwards opaque [`crate::e2ee::E2eeEnvelope`] JSON frames between a `host`
//!   (`qioqiod` / `qioqio-remote-server`) and connected `client`s (`Mobile` / `Browser`) inside a
//!   `room_id` without ever possessing X25519 private keys or AES-256-GCM session keys.
//! - Ciphertext tampering, role reflection, or replay is rejected cryptographically end-to-end.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, mpsc, watch};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, accept_hdr_async, connect_async};

use crate::e2ee::{E2eeChannel, E2eeEnvelope, E2eeRole};
use crate::error::{DaemonError, DaemonResult};
use crate::protocol::MAX_FRAME_BYTES;

#[derive(Default)]
struct RelayRoom {
    host: Option<mpsc::UnboundedSender<String>>,
    clients: Vec<(u64, mpsc::UnboundedSender<String>)>,
}

/// Stateless zero-knowledge WebSocket Relay forwarding E2EE ciphertext between hosts and clients.
pub struct RelayServer {
    listener: TcpListener,
    local_addr: SocketAddr,
    rooms: Arc<Mutex<HashMap<String, RelayRoom>>>,
    next_client_id: Arc<std::sync::atomic::AtomicU64>,
    shutdown_tx: watch::Sender<bool>,
}

impl RelayServer {
    pub async fn bind(addr: SocketAddr) -> DaemonResult<Self> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let (shutdown_tx, _) = watch::channel(false);
        Ok(Self {
            listener,
            local_addr,
            rooms: Arc::new(Mutex::new(HashMap::new())),
            next_client_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            shutdown_tx,
        })
    }

    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[must_use]
    pub fn shutdown_handle(&self) -> watch::Sender<bool> {
        self.shutdown_tx.clone()
    }

    /// Runs the zero-knowledge relay loop until shutdown.
    pub async fn serve(self) -> DaemonResult<()> {
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                accepted = self.listener.accept() => {
                    let (stream, _) = accepted?;
                    let rooms = Arc::clone(&self.rooms);
                    let next_id = Arc::clone(&self.next_client_id);
                    tokio::spawn(async move {
                        let _ = handle_relay_socket(rooms, next_id, stream).await;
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

fn relay_err(status: StatusCode, msg: &str) -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(Some(msg.to_owned()))
        .unwrap_or_else(|_| {
            tokio_tungstenite::tungstenite::http::Response::new(Some(msg.to_owned()))
        })
}

#[allow(clippy::result_large_err)]
async fn handle_relay_socket(
    rooms: Arc<Mutex<HashMap<String, RelayRoom>>>,
    next_id: Arc<std::sync::atomic::AtomicU64>,
    stream: TcpStream,
) -> DaemonResult<()> {
    let meta_slot = Arc::new(std::sync::Mutex::new(None::<(String, E2eeRole)>));
    let meta_cb = Arc::clone(&meta_slot);

    let ws = accept_hdr_async(stream, move |req: &Request, resp: Response| {
        let path = req.uri().path();
        let query = req.uri().query().unwrap_or("");
        let Some(room_id) = path.strip_prefix("/relay/") else {
            return Err(relay_err(StatusCode::NOT_FOUND, "expected /relay/<room_id>"));
        };
        if room_id.is_empty()
            || room_id.len() > 128
            || !room_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(relay_err(StatusCode::BAD_REQUEST, "invalid room_id"));
        }
        let role = match query
            .split('&')
            .find_map(|p| p.strip_prefix("role="))
            .unwrap_or("")
        {
            "host" => E2eeRole::Host,
            "client" => E2eeRole::Client,
            _ => return Err(relay_err(StatusCode::BAD_REQUEST, "missing role=host|client")),
        };
        if let Ok(mut guard) = meta_cb.lock() {
            *guard = Some((room_id.to_owned(), role));
        }
        Ok(resp)
    })
    .await
    .map_err(|e| DaemonError::Protocol(format!("relay handshake failed: {e}")))?;

    let Some((room_id, role)) = meta_slot.lock().ok().and_then(|mut g| g.take()) else {
        return Ok(());
    };
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let client_id = next_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    {
        let mut guard = rooms.lock().await;
        let room = guard.entry(room_id.clone()).or_default();
        match role {
            E2eeRole::Host => room.host = Some(tx),
            E2eeRole::Client => room.clients.push((client_id, tx)),
        }
    }

    let (mut sink, mut stream) = ws.split();
    let writer_task = tokio::spawn(async move {
        while let Some(payload) = rx.recv().await {
            if sink.send(Message::Text(payload.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(text) => {
                if text.len() > MAX_FRAME_BYTES {
                    break;
                }
                // Relay validates envelope framing only; never touches or sees plaintext.
                if serde_json::from_str::<E2eeEnvelope>(text.as_str()).is_err() {
                    continue;
                }
                let guard = rooms.lock().await;
                if let Some(room) = guard.get(&room_id) {
                    match role {
                        E2eeRole::Host => {
                            for (_, c_tx) in &room.clients {
                                let _ = c_tx.send(text.to_string());
                            }
                        }
                        E2eeRole::Client => {
                            if let Some(h_tx) = &room.host {
                                let _ = h_tx.send(text.to_string());
                            }
                        }
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer_task.abort();
    let mut guard = rooms.lock().await;
    if let Some(room) = guard.get_mut(&room_id) {
        match role {
            E2eeRole::Host => room.host = None,
            E2eeRole::Client => room.clients.retain(|(id, _)| *id != client_id),
        }
        if room.host.is_none() && room.clients.is_empty() {
            guard.remove(&room_id);
        }
    }
    Ok(())
}

/// End-to-end encrypted Relay peer wrapping a WebSocket connection + [`E2eeChannel`].
pub struct E2eeRelayPeer {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    channel: E2eeChannel,
}

impl E2eeRelayPeer {
    /// Connects to `ws://<relay>/relay/<room_id>?role=host|client` using a derived [`E2eeChannel`].
    pub async fn connect(
        relay_base_ws: &str,
        room_id: &str,
        role: E2eeRole,
        channel: E2eeChannel,
    ) -> DaemonResult<Self> {
        let role_str = match role {
            E2eeRole::Host => "host",
            E2eeRole::Client => "client",
        };
        let url = format!(
            "{}/relay/{}?role={role_str}",
            relay_base_ws.trim_end_matches('/'),
            room_id
        );
        let (ws, _) = connect_async(&url)
            .await
            .map_err(|e| DaemonError::Protocol(format!("relay connect failed: {e}")))?;
        Ok(Self { ws, channel })
    }

    /// Encrypts `plaintext` with AES-256-GCM and transmits only ciphertext to the Relay.
    pub async fn send_encrypted(&mut self, plaintext: &[u8]) -> DaemonResult<()> {
        let env = self.channel.encrypt(plaintext)?;
        let json = serde_json::to_string(&env)?;
        self.ws
            .send(Message::Text(json.into()))
            .await
            .map_err(|e| DaemonError::Protocol(format!("relay send failed: {e}")))?;
        Ok(())
    }

    /// Receives an opaque [`E2eeEnvelope`] from the Relay and decrypts/authenticates it locally.
    pub async fn recv_decrypted(&mut self) -> DaemonResult<Option<Vec<u8>>> {
        while let Some(item) = self.ws.next().await {
            let msg = item.map_err(|e| DaemonError::Protocol(format!("relay read failed: {e}")))?;
            match msg {
                Message::Text(text) => {
                    let env: E2eeEnvelope = serde_json::from_str(text.as_str())?;
                    return Ok(Some(self.channel.decrypt(&env)?));
                }
                Message::Close(_) => return Ok(None),
                _ => continue,
            }
        }
        Ok(None)
    }

    pub async fn close(&mut self) {
        let _ = self.ws.close(None).await;
    }
}
