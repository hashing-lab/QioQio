//! Credit-based windowed binary stream multiplexer (Mux v2) for SSH stdio proxy tunnels.
//!
//! Features:
//! - Magic sentinel preamble (`\0QIOQIO_MUX_V2 <nonce>\n`) that cleanly skips stray remote
//!   `.bashrc` / `/etc/motd` stdout banners before entering binary mode.
//! - 8-byte binary cleanliness probe detecting CRLF translation or PTY mangling immediately.
//! - Per-stream credit-based flow control (256 KiB default window) with priority scheduling for
//!   control/window/ping frames so flooding PTY or Git Diff streams never block HITL approvals.
//! - Zero `unsafe` code and zero external multiplexer crate dependencies.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot};

use crate::error::{DaemonError, DaemonResult};
use crate::remote_protocol::{MuxChannelKind, MuxOpenMetadata};

/// Magic sentinel prefix emitted by `qioqio-remote-server proxy` before binary mux frames begin.
pub const MUX_SENTINEL_PREFIX: &[u8] = b"\x00QIOQIO_MUX_V2 ";

/// 8-byte binary cleanliness probe covering NUL, LF, CR, ESC, high-bit bytes, and DEL.
pub const MUX_BINARY_PROBE: [u8; 8] = [0x00, 0x0A, 0x0D, 0x1B, 0xFF, 0x7F, 0x80, 0xFE];

/// Maximum stray banner bytes tolerated before the sentinel during SSH startup (64 KiB).
pub const MUX_MAX_BANNER_BYTES: usize = 64 * 1024;

/// Default per-stream receive/send flow-control window (256 KiB).
pub const MUX_DEFAULT_WINDOW: u32 = 256 * 1024;

/// Maximum single `Data` chunk written per frame (16 KiB) for fair stream interleaving.
pub const MUX_DATA_CHUNK_BYTES: usize = 16 * 1024;

/// Maximum permitted single frame payload accepted from peer (1 MiB).
pub const MUX_MAX_FRAME_PAYLOAD: usize = 1024 * 1024;

/// Minimum accumulated read bytes before issuing a `WindowUpdate` credit grant (32 KiB).
const WINDOW_UPDATE_THRESHOLD: u32 = 32 * 1024;

const FRAME_HEADER_LEN: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum FrameType {
    Open = 1,
    Data = 2,
    WindowUpdate = 3,
    Close = 4,
    Reset = 5,
    Ping = 6,
    Pong = 7,
    GoAway = 8,
}

impl FrameType {
    const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Open),
            2 => Some(Self::Data),
            3 => Some(Self::WindowUpdate),
            4 => Some(Self::Close),
            5 => Some(Self::Reset),
            6 => Some(Self::Ping),
            7 => Some(Self::Pong),
            8 => Some(Self::GoAway),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct MuxFrame {
    kind: FrameType,
    flags: u8,
    stream_id: u32,
    payload: Vec<u8>,
}

impl MuxFrame {
    fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(FRAME_HEADER_LEN + self.payload.len());
        buf.push(self.kind as u8);
        buf.push(self.flags);
        buf.extend_from_slice(&0u16.to_be_bytes());
        buf.extend_from_slice(&self.stream_id.to_be_bytes());
        buf.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        buf.extend_from_slice(&self.payload);
        buf
    }

    async fn read_from<R: AsyncRead + Unpin>(reader: &mut R) -> DaemonResult<Option<Self>> {
        let mut header = [0u8; FRAME_HEADER_LEN];
        match reader.read_exact(&mut header).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(DaemonError::Io(e)),
        }
        let kind = FrameType::from_u8(header[0]).ok_or_else(|| {
            DaemonError::Protocol(format!("unknown mux frame type {}", header[0]))
        })?;
        let flags = header[1];
        let stream_id = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        let len = u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize;
        if len > MUX_MAX_FRAME_PAYLOAD {
            return Err(DaemonError::Protocol(format!(
                "mux frame payload {len} exceeds maximum {MUX_MAX_FRAME_PAYLOAD}"
            )));
        }
        let mut payload = vec![0u8; len];
        if len > 0 {
            reader.read_exact(&mut payload).await?;
        }
        Ok(Some(Self {
            kind,
            flags,
            stream_id,
            payload,
        }))
    }
}

/// Writes the Mux v2 sentinel line + 8-byte binary cleanliness probe to `writer`.
pub async fn write_mux_preamble<W: AsyncWrite + Unpin>(
    writer: &mut W,
    nonce: &str,
) -> DaemonResult<()> {
    if nonce.is_empty() || nonce.bytes().any(|b| !b.is_ascii_alphanumeric() && b != b'-' && b != b'_') {
        return Err(DaemonError::InvalidTarget(format!(
            "invalid mux handshake nonce '{nonce}'"
        )));
    }
    let mut preamble = Vec::with_capacity(MUX_SENTINEL_PREFIX.len() + nonce.len() + 1 + MUX_BINARY_PROBE.len());
    preamble.extend_from_slice(MUX_SENTINEL_PREFIX);
    preamble.extend_from_slice(nonce.as_bytes());
    preamble.push(b'\n');
    preamble.extend_from_slice(&MUX_BINARY_PROBE);
    writer.write_all(&preamble).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads past up to `max_banner_bytes` of stray stdout banner text until the matching Mux v2
/// sentinel is found, then validates the 8-byte binary cleanliness probe.
///
/// Returns the captured pre-sentinel banner text (for diagnostics) on success.
pub async fn read_mux_preamble<R: AsyncRead + Unpin>(
    reader: &mut R,
    expected_nonce: &str,
    max_banner_bytes: usize,
) -> DaemonResult<String> {
    let mut needle = Vec::with_capacity(MUX_SENTINEL_PREFIX.len() + expected_nonce.len() + 1);
    needle.extend_from_slice(MUX_SENTINEL_PREFIX);
    needle.extend_from_slice(expected_nonce.as_bytes());
    needle.push(b'\n');

    let mut scanned = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match reader.read_exact(&mut byte).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                let preview = String::from_utf8_lossy(&scanned);
                return Err(DaemonError::Protocol(format!(
                    "remote stream closed before Mux v2 sentinel (captured banner: {:?})",
                    preview.trim()
                )));
            }
            Err(e) => return Err(DaemonError::Io(e)),
        }
        scanned.push(byte[0]);
        if scanned.ends_with(&needle) {
            break;
        }
        if scanned.len() > max_banner_bytes.saturating_add(needle.len()) {
            return Err(DaemonError::Protocol(format!(
                "remote stdout exceeded {max_banner_bytes} bytes without emitting Mux v2 sentinel"
            )));
        }
    }

    let mut probe = [0u8; MUX_BINARY_PROBE.len()];
    reader.read_exact(&mut probe).await.map_err(|e| {
        DaemonError::Protocol(format!(
            "failed reading 8-byte binary cleanliness probe after sentinel: {e}"
        ))
    })?;
    if probe != MUX_BINARY_PROBE {
        return Err(DaemonError::Protocol(format!(
            "remote stdio stream corrupted binary probe (expected {:02x?}, got {:02x?}); \
             ensure SSH uses -T without PowerShell/PTY text translation",
            MUX_BINARY_PROBE, probe
        )));
    }

    let banner_len = scanned.len().saturating_sub(needle.len());
    Ok(String::from_utf8_lossy(&scanned[..banner_len]).into_owned())
}

/// Role determining stream ID parity (`Client`: odd `1, 3, 5...`, `Server`: even `2, 4, 6...`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MuxRole {
    Client,
    Server,
}

type StreamChunkSender = mpsc::UnboundedSender<Result<Vec<u8>, String>>;

struct StreamEntry {
    recv_tx: std::sync::Mutex<Option<StreamChunkSender>>,
    send_window: Arc<Semaphore>,
    peer_closed: AtomicBool,
    local_closed: AtomicBool,
}

impl StreamEntry {
    fn send_recv(&self, item: Result<Vec<u8>, String>) -> bool {
        let Ok(guard) = self.recv_tx.lock() else {
            return false;
        };
        guard.as_ref().is_some_and(|tx| tx.send(item).is_ok())
    }

    fn close_recv(&self) {
        if let Ok(mut guard) = self.recv_tx.lock() {
            guard.take();
        }
    }
}

struct MuxShared {
    control_tx: mpsc::UnboundedSender<MuxFrame>,
    data_tx: mpsc::UnboundedSender<MuxFrame>,
    streams: Mutex<HashMap<u32, Arc<StreamEntry>>>,
    pending_pings: Mutex<HashMap<u32, oneshot::Sender<Instant>>>,
    next_stream_id: AtomicU32,
    next_ping_seq: AtomicU32,
    closed: AtomicBool,
}

/// Active multiplexed connection supporting concurrent flow-controlled bidirectional streams.
#[derive(Clone)]
pub struct MuxConnection {
    shared: Arc<MuxShared>,
}

/// Inbound stream receiver for accepting peer-opened channels.
pub struct MuxIncoming {
    rx: mpsc::UnboundedReceiver<MuxStream>,
}

impl MuxIncoming {
    /// Awaits the next logical stream opened by the remote peer, or `None` when closed.
    pub async fn accept(&mut self) -> Option<MuxStream> {
        self.rx.recv().await
    }
}

/// Bidirectional credit-flow-controlled logical stream over a [`MuxConnection`].
pub struct MuxStream {
    stream_id: u32,
    kind: MuxChannelKind,
    metadata: MuxOpenMetadata,
    shared: Arc<MuxShared>,
    send_window: Arc<Semaphore>,
    recv_rx: mpsc::UnboundedReceiver<Result<Vec<u8>, String>>,
    pending_window_credit: u32,
    write_closed: bool,
}

impl MuxConnection {
    /// Spawns background reader and priority-fair writer tasks over arbitrary async byte halves.
    pub fn start<R, W>(role: MuxRole, reader: R, writer: W) -> (Self, MuxIncoming)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (control_tx, control_rx) = mpsc::unbounded_channel::<MuxFrame>();
        let (data_tx, data_rx) = mpsc::unbounded_channel::<MuxFrame>();
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel::<MuxStream>();

        let initial_id = match role {
            MuxRole::Client => 1,
            MuxRole::Server => 2,
        };
        let shared = Arc::new(MuxShared {
            control_tx,
            data_tx,
            streams: Mutex::new(HashMap::new()),
            pending_pings: Mutex::new(HashMap::new()),
            next_stream_id: AtomicU32::new(initial_id),
            next_ping_seq: AtomicU32::new(1),
            closed: AtomicBool::new(false),
        });

        tokio::spawn(run_writer_loop(Arc::clone(&shared), writer, control_rx, data_rx));
        tokio::spawn(run_reader_loop(Arc::clone(&shared), reader, incoming_tx));

        (Self { shared }, MuxIncoming { rx: incoming_rx })
    }

    /// Returns whether the underlying transport has terminated.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }

    /// Opens a new bidirectional logical stream with `kind` and `metadata`.
    pub async fn open_stream(
        &self,
        kind: MuxChannelKind,
        metadata: MuxOpenMetadata,
    ) -> DaemonResult<MuxStream> {
        if self.is_closed() {
            return Err(DaemonError::TransportClosed);
        }
        let stream_id = self.shared.next_stream_id.fetch_add(2, Ordering::Relaxed);
        let payload = serde_json::to_vec(&metadata)?;
        if payload.len() > MUX_MAX_FRAME_PAYLOAD {
            return Err(DaemonError::Protocol("mux open metadata exceeds max frame size".to_owned()));
        }

        let (recv_tx, recv_rx) = mpsc::unbounded_channel();
        let send_window = Arc::new(Semaphore::new(MUX_DEFAULT_WINDOW as usize));
        let entry = Arc::new(StreamEntry {
            recv_tx: std::sync::Mutex::new(Some(recv_tx)),
            send_window: Arc::clone(&send_window),
            peer_closed: AtomicBool::new(false),
            local_closed: AtomicBool::new(false),
        });
        self.shared.streams.lock().await.insert(stream_id, entry);

        self.shared
            .control_tx
            .send(MuxFrame {
                kind: FrameType::Open,
                flags: kind as u8,
                stream_id,
                payload,
            })
            .map_err(|_| DaemonError::TransportClosed)?;

        Ok(MuxStream {
            stream_id,
            kind,
            metadata,
            shared: Arc::clone(&self.shared),
            send_window,
            recv_rx,
            pending_window_credit: 0,
            write_closed: false,
        })
    }

    /// Sends a keepalive `Ping` and waits up to `timeout` for `Pong`, returning measured RTT.
    pub async fn ping(&self, timeout: Duration) -> DaemonResult<Duration> {
        if self.is_closed() {
            return Err(DaemonError::TransportClosed);
        }
        let seq = self.shared.next_ping_seq.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let (tx, rx) = oneshot::channel();
        self.shared.pending_pings.lock().await.insert(seq, tx);

        if self
            .shared
            .control_tx
            .send(MuxFrame {
                kind: FrameType::Ping,
                flags: 0,
                stream_id: seq,
                payload: Vec::new(),
            })
            .is_err()
        {
            self.shared.pending_pings.lock().await.remove(&seq);
            return Err(DaemonError::TransportClosed);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(done)) => Ok(done.saturating_duration_since(started)),
            Ok(Err(_)) => Err(DaemonError::TransportClosed),
            Err(_) => {
                self.shared.pending_pings.lock().await.remove(&seq);
                Err(DaemonError::Timeout(format!(
                    "mux ping seq={seq} timed out after {}ms",
                    timeout.as_millis()
                )))
            }
        }
    }

    /// Initiates a clean mux shutdown (`GoAway`).
    pub fn close(&self) {
        if !self.shared.closed.swap(true, Ordering::AcqRel) {
            let _ = self.shared.control_tx.send(MuxFrame {
                kind: FrameType::GoAway,
                flags: 0,
                stream_id: 0,
                payload: Vec::new(),
            });
        }
    }
}

impl MuxStream {
    #[must_use]
    pub const fn stream_id(&self) -> u32 {
        self.stream_id
    }

    #[must_use]
    pub const fn kind(&self) -> MuxChannelKind {
        self.kind
    }

    #[must_use]
    pub fn metadata(&self) -> &MuxOpenMetadata {
        &self.metadata
    }

    /// Writes `data` in flow-controlled `<= 16 KiB` chunks respecting peer window credits.
    pub async fn write_all(&mut self, data: &[u8]) -> DaemonResult<()> {
        if self.write_closed || self.shared.closed.load(Ordering::Acquire) {
            return Err(DaemonError::TransportClosed);
        }
        let mut offset = 0;
        while offset < data.len() {
            let chunk_len = (data.len() - offset).min(MUX_DATA_CHUNK_BYTES);
            let permit = self
                .send_window
                .acquire_many(chunk_len as u32)
                .await
                .map_err(|_| DaemonError::TransportClosed)?;
            permit.forget();

            if self.shared.closed.load(Ordering::Acquire) {
                return Err(DaemonError::TransportClosed);
            }
            let chunk = data[offset..offset + chunk_len].to_vec();
            self.shared
                .data_tx
                .send(MuxFrame {
                    kind: FrameType::Data,
                    flags: 0,
                    stream_id: self.stream_id,
                    payload: chunk,
                })
                .map_err(|_| DaemonError::TransportClosed)?;
            offset += chunk_len;
        }
        Ok(())
    }

    /// Receives the next payload chunk (`Ok(None)` on clean peer EOF) and replenishes peer window.
    pub async fn recv_chunk(&mut self) -> DaemonResult<Option<Vec<u8>>> {
        match self.recv_rx.recv().await {
            Some(Ok(bytes)) => {
                if !bytes.is_empty() {
                    self.pending_window_credit =
                        self.pending_window_credit.saturating_add(bytes.len() as u32);
                    if self.pending_window_credit >= WINDOW_UPDATE_THRESHOLD {
                        let grant = self.pending_window_credit;
                        self.pending_window_credit = 0;
                        let _ = self.shared.control_tx.send(MuxFrame {
                            kind: FrameType::WindowUpdate,
                            flags: 0,
                            stream_id: self.stream_id,
                            payload: grant.to_be_bytes().to_vec(),
                        });
                    }
                }
                Ok(Some(bytes))
            }
            Some(Err(reason)) => Err(DaemonError::Protocol(format!(
                "mux stream {} reset by peer: {reason}",
                self.stream_id
            ))),
            None => Ok(None),
        }
    }

    /// Sends a single length-free newline-delimited JSON payload over this stream.
    pub async fn write_json_line<T: serde::Serialize>(&mut self, value: &T) -> DaemonResult<()> {
        let mut encoded = serde_json::to_vec(value)?;
        encoded.push(b'\n');
        self.write_all(&encoded).await
    }

    /// Half-closes the outbound write direction (`Close` frame queued on `data_tx` so it never
    /// overtakes preceding `Data` frames for this stream).
    pub async fn shutdown(&mut self) -> DaemonResult<()> {
        if !self.write_closed {
            self.write_closed = true;
            let mut guard = self.shared.streams.lock().await;
            if let Some(entry) = guard.get(&self.stream_id) {
                entry.local_closed.store(true, Ordering::Release);
                if entry.peer_closed.load(Ordering::Acquire) {
                    guard.remove(&self.stream_id);
                }
            }
            drop(guard);
            let _ = self.shared.data_tx.send(MuxFrame {
                kind: FrameType::Close,
                flags: 0,
                stream_id: self.stream_id,
                payload: Vec::new(),
            });
        }
        Ok(())
    }

    /// Adapts this logical stream into a standard [`tokio::io::DuplexStream`] (`AsyncRead + AsyncWrite`)
    /// so existing NDJSON / `DaemonClient` / `serve_connection` stacks attach seamlessly.
    #[must_use]
    pub fn into_async_io(mut self) -> DuplexStream {
        let (client_side, mut mux_side) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let (mut rd, mut wr) = tokio::io::split(&mut mux_side);
            let mut out_buf = vec![0u8; MUX_DATA_CHUNK_BYTES];
            let mut local_eof = false;
            let mut remote_eof = false;

            while !local_eof || !remote_eof {
                tokio::select! {
                    read_res = rd.read(&mut out_buf), if !local_eof => {
                        match read_res {
                            Ok(0) => {
                                local_eof = true;
                                let _ = self.shutdown().await;
                            }
                            Ok(n) => {
                                if self.write_all(&out_buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                            Err(_) => {
                                let _ = self.shutdown().await;
                                break;
                            }
                        }
                    }
                    chunk_res = self.recv_chunk(), if !remote_eof => {
                        match chunk_res {
                            Ok(Some(bytes)) => {
                                if wr.write_all(&bytes).await.is_err() {
                                    break;
                                }
                            }
                            Ok(None) | Err(_) => {
                                remote_eof = true;
                                let _ = wr.shutdown().await;
                            }
                        }
                    }
                }
            }
        });
        client_side
    }
}

impl Drop for MuxStream {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.streams.try_lock()
            && let Some(entry) = guard.get(&self.stream_id)
        {
            entry.local_closed.store(true, Ordering::Release);
            if entry.peer_closed.load(Ordering::Acquire) {
                guard.remove(&self.stream_id);
            }
        }
        if !self.write_closed && !self.shared.closed.load(Ordering::Acquire) {
            let _ = self.shared.data_tx.send(MuxFrame {
                kind: FrameType::Close,
                flags: 0,
                stream_id: self.stream_id,
                payload: Vec::new(),
            });
        }
    }
}

async fn run_writer_loop<W: AsyncWrite + Unpin>(
    shared: Arc<MuxShared>,
    mut writer: W,
    mut control_rx: mpsc::UnboundedReceiver<MuxFrame>,
    mut data_rx: mpsc::UnboundedReceiver<MuxFrame>,
) {
    loop {
        // Biased selection guarantees control / ping / window-update frames are never starved
        // by high-throughput PTY or Diff data streams.
        let frame = tokio::select! {
            biased;
            ctrl = control_rx.recv() => match ctrl {
                Some(f) => f,
                None => break,
            },
            data = data_rx.recv() => match data {
                Some(f) => f,
                None => break,
            },
        };
        let is_goaway = frame.kind == FrameType::GoAway;
        let encoded = frame.encode();
        if writer.write_all(&encoded).await.is_err() || writer.flush().await.is_err() {
            break;
        }
        if is_goaway {
            break;
        }
    }
    teardown_shared(&shared).await;
}

async fn run_reader_loop<R: AsyncRead + Unpin>(
    shared: Arc<MuxShared>,
    mut reader: R,
    incoming_tx: mpsc::UnboundedSender<MuxStream>,
) {
    while let Ok(Some(frame)) = MuxFrame::read_from(&mut reader).await {
        match frame.kind {
            FrameType::Open => {
                let Some(ch_kind) = MuxChannelKind::from_u8(frame.flags) else {
                    let _ = shared.control_tx.send(MuxFrame {
                        kind: FrameType::Reset,
                        flags: 0,
                        stream_id: frame.stream_id,
                        payload: b"unknown channel kind".to_vec(),
                    });
                    continue;
                };
                let metadata: MuxOpenMetadata = if frame.payload.is_empty() {
                    MuxOpenMetadata::default()
                } else {
                    match serde_json::from_slice(&frame.payload) {
                        Ok(m) => m,
                        Err(e) => {
                            let _ = shared.control_tx.send(MuxFrame {
                                kind: FrameType::Reset,
                                flags: 0,
                                stream_id: frame.stream_id,
                                payload: format!("invalid open metadata: {e}").into_bytes(),
                            });
                            continue;
                        }
                    }
                };
                let (recv_tx, recv_rx) = mpsc::unbounded_channel();
                let send_window = Arc::new(Semaphore::new(MUX_DEFAULT_WINDOW as usize));
                let entry = Arc::new(StreamEntry {
                    recv_tx: std::sync::Mutex::new(Some(recv_tx)),
                    send_window: Arc::clone(&send_window),
                    peer_closed: AtomicBool::new(false),
                    local_closed: AtomicBool::new(false),
                });
                shared.streams.lock().await.insert(frame.stream_id, entry);
                let stream = MuxStream {
                    stream_id: frame.stream_id,
                    kind: ch_kind,
                    metadata,
                    shared: Arc::clone(&shared),
                    send_window,
                    recv_rx,
                    pending_window_credit: 0,
                    write_closed: false,
                };
                if incoming_tx.send(stream).is_err() {
                    break;
                }
            }
            FrameType::Data => {
                let entry = shared.streams.lock().await.get(&frame.stream_id).cloned();
                if let Some(entry) = entry
                    && !entry.send_recv(Ok(frame.payload))
                {
                    entry.close_recv();
                }
            }
            FrameType::WindowUpdate => {
                if frame.payload.len() == 4 {
                    let delta = u32::from_be_bytes([
                        frame.payload[0],
                        frame.payload[1],
                        frame.payload[2],
                        frame.payload[3],
                    ]);
                    if let Some(entry) = shared.streams.lock().await.get(&frame.stream_id) {
                        let avail = entry.send_window.available_permits();
                        let max_add = Semaphore::MAX_PERMITS.saturating_sub(avail);
                        let safe_add = (delta as usize).min(max_add);
                        if safe_add > 0 {
                            entry.send_window.add_permits(safe_add);
                        }
                    }
                }
            }
            FrameType::Close => {
                let mut guard = shared.streams.lock().await;
                if let Some(entry) = guard.get(&frame.stream_id).cloned() {
                    entry.peer_closed.store(true, Ordering::Release);
                    entry.close_recv();
                    if entry.local_closed.load(Ordering::Acquire) {
                        guard.remove(&frame.stream_id);
                    }
                }
            }
            FrameType::Reset => {
                let reason = String::from_utf8_lossy(&frame.payload).into_owned();
                if let Some(entry) = shared.streams.lock().await.remove(&frame.stream_id) {
                    let _ = entry.send_recv(Err(reason));
                    entry.close_recv();
                    entry.send_window.close();
                }
            }
            FrameType::Ping => {
                let _ = shared.control_tx.send(MuxFrame {
                    kind: FrameType::Pong,
                    flags: 0,
                    stream_id: frame.stream_id,
                    payload: Vec::new(),
                });
            }
            FrameType::Pong => {
                if let Some(tx) = shared.pending_pings.lock().await.remove(&frame.stream_id) {
                    let _ = tx.send(Instant::now());
                }
            }
            FrameType::GoAway => {
                break;
            }
        }
    }
    teardown_shared(&shared).await;
}

async fn teardown_shared(shared: &MuxShared) {
    shared.closed.store(true, Ordering::Release);
    let streams = {
        let mut guard = shared.streams.lock().await;
        std::mem::take(&mut *guard)
    };
    for (_, entry) in streams {
        entry.send_window.close();
    }
    shared.pending_pings.lock().await.clear();
}
