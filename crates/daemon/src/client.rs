use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Child;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use qioqio_core::SessionId;

use crate::error::{DaemonError, DaemonResult};
use crate::protocol::{
    ClientFrame, MAX_FRAME_BYTES, PROTOCOL_VERSION, ServerFrame, SessionStatusSnapshot,
    decode_server_frame, encode_client_frame, read_ndjson_line,
};

/// Buffered async stream transport with optional managed child process.
pub struct StreamTransport {
    pub reader: BufReader<Box<dyn AsyncRead + Unpin + Send>>,
    pub writer: Box<dyn AsyncWrite + Unpin + Send>,
    pub child: Option<Child>,
}

/// Underlying transport stream owned by [`DaemonClient`].
pub enum ClientTransport {
    Stream(Box<StreamTransport>),
    WebSocket(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
}

/// Low-level framing client speaking [`ClientFrame`] / [`ServerFrame`] over IPC, stdio/SSH, or WS.
pub struct DaemonClient {
    transport: ClientTransport,
    max_frame_bytes: usize,
}

impl DaemonClient {
    /// Wraps arbitrary async read/write halves (local IPC, duplex test pipes, etc.).
    pub fn from_stream<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::from_stream_with_child(reader, writer, None)
    }

    /// Wraps async read/write halves alongside an optional child process (e.g. `ssh` tunnel).
    pub fn from_stream_with_child<R, W>(reader: R, writer: W, child: Option<Child>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            transport: ClientTransport::Stream(Box::new(StreamTransport {
                reader: BufReader::new(Box::new(reader)),
                writer: Box::new(writer),
                child,
            })),
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }

    /// Wraps an established WebSocket client connection.
    pub fn from_websocket(ws: WebSocketStream<MaybeTlsStream<TcpStream>>) -> Self {
        Self {
            transport: ClientTransport::WebSocket(Box::new(ws)),
            max_frame_bytes: MAX_FRAME_BYTES,
        }
    }

    /// Sends a single [`ClientFrame`] over the active transport.
    pub async fn send(&mut self, frame: &ClientFrame) -> DaemonResult<()> {
        match &mut self.transport {
            ClientTransport::Stream(stream) => {
                let encoded = encode_client_frame(frame)?;
                stream.writer.write_all(encoded.as_bytes()).await?;
                stream.writer.flush().await?;
                Ok(())
            }
            ClientTransport::WebSocket(ws) => {
                let encoded = serde_json::to_string(frame)?;
                ws.send(Message::Text(encoded.into()))
                    .await
                    .map_err(|e| DaemonError::Protocol(format!("websocket send: {e}")))?;
                Ok(())
            }
        }
    }

    /// Receives the next [`ServerFrame`], or `Ok(None)` when the transport closes cleanly.
    pub async fn recv(&mut self) -> DaemonResult<Option<ServerFrame>> {
        match &mut self.transport {
            ClientTransport::Stream(stream) => {
                while let Some(line) =
                    read_ndjson_line(&mut stream.reader, self.max_frame_bytes).await?
                {
                    if line.trim().is_empty() {
                        continue;
                    }
                    return Ok(Some(decode_server_frame(&line)?));
                }
                Ok(None)
            }
            ClientTransport::WebSocket(ws) => {
                while let Some(item) = ws.next().await {
                    let msg = item
                        .map_err(|e| DaemonError::Protocol(format!("websocket recv: {e}")))?;
                    match msg {
                        Message::Text(text) => return Ok(Some(decode_server_frame(text.as_str())?)),
                        Message::Close(_) => return Ok(None),
                        Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                        Message::Binary(_) => {
                            return Err(DaemonError::Protocol(
                                "unexpected binary frame from daemon WebSocket".to_owned(),
                            ));
                        }
                    }
                }
                Ok(None)
            }
        }
    }

    /// Sends `ClientFrame::Hello` and awaits `ServerFrame::Welcome` (surfacing `Error` frames).
    pub async fn handshake(
        &mut self,
        auth_token: Option<String>,
        client_os: String,
        subscribe_from_seq: u64,
    ) -> DaemonResult<WelcomeInfo> {
        self.send(&ClientFrame::Hello {
            protocol_version: PROTOCOL_VERSION,
            auth_token,
            client_os,
            subscribe_from_seq,
        })
        .await?;

        match self.recv().await? {
            Some(ServerFrame::Welcome {
                session_id,
                server_os,
                current_head_seq,
                status_snapshot,
            }) => Ok(WelcomeInfo {
                session_id,
                server_os,
                current_head_seq,
                status_snapshot,
            }),
            Some(ServerFrame::Error { code, message }) => {
                if code == "unauthorized" {
                    Err(DaemonError::Unauthorized(message))
                } else {
                    Err(DaemonError::Protocol(format!("{code}: {message}")))
                }
            }
            Some(other) => Err(DaemonError::Protocol(format!(
                "expected Welcome after Hello, got {other:?}"
            ))),
            None => Err(DaemonError::TransportClosed),
        }
    }

    /// Gracefully sends `Detach`, closes the outbound transport, and reaps any tunnel child process.
    pub async fn close_gracefully(&mut self) -> DaemonResult<()> {
        let _ = self.send(&ClientFrame::Detach).await;
        match &mut self.transport {
            ClientTransport::Stream(stream) => {
                let _ = stream.writer.shutdown().await;
                if let Some(mut proc) = stream.child.take() {
                    match tokio::time::timeout(Duration::from_secs(2), proc.wait()).await {
                        Ok(_) => {}
                        Err(_) => {
                            let _ = proc.kill().await;
                            let _ = proc.wait().await;
                        }
                    }
                }
            }
            ClientTransport::WebSocket(ws) => {
                let _ = ws.close().await;
            }
        }
        Ok(())
    }
}

/// Handshake metadata returned by the daemon in `ServerFrame::Welcome`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WelcomeInfo {
    pub session_id: SessionId,
    pub server_os: String,
    pub current_head_seq: u64,
    pub status_snapshot: SessionStatusSnapshot,
}

/// Live attached client session tracking the highest received event sequence for reconnects.
pub struct AttachedSession {
    pub welcome: WelcomeInfo,
    pub last_received_seq: u64,
    client: DaemonClient,
}

impl AttachedSession {
    /// Wraps an already-handshaken client into an [`AttachedSession`].
    pub fn from_parts(welcome: WelcomeInfo, subscribe_from_seq: u64, client: DaemonClient) -> Self {
        Self {
            welcome,
            last_received_seq: subscribe_from_seq,
            client,
        }
    }

    /// Returns the attached session ID.
    pub fn session_id(&self) -> &SessionId {
        &self.welcome.session_id
    }

    /// Returns the status snapshot received during handshake.
    pub fn status_snapshot(&self) -> &SessionStatusSnapshot {
        &self.welcome.status_snapshot
    }

    /// Sends a control frame to the daemon.
    pub async fn send(&mut self, frame: &ClientFrame) -> DaemonResult<()> {
        self.client.send(frame).await
    }

    /// Receives the next server frame and advances `last_received_seq` on `EventDelta`.
    pub async fn recv(&mut self) -> DaemonResult<Option<ServerFrame>> {
        let frame = self.client.recv().await?;
        if let Some(ServerFrame::EventDelta { seq, .. }) = &frame {
            self.last_received_seq = self.last_received_seq.max(*seq);
        }
        Ok(frame)
    }

    /// Gracefully detaches this client while leaving the remote/background daemon running.
    pub async fn detach(&mut self) -> DaemonResult<DetachReceipt> {
        self.client.close_gracefully().await?;
        Ok(DetachReceipt {
            session_id: self.welcome.session_id.clone(),
            last_received_seq: self.last_received_seq,
        })
    }
}

/// Summary returned after gracefully detaching from a daemon session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetachReceipt {
    pub session_id: SessionId,
    pub last_received_seq: u64,
}
