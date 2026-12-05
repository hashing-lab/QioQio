//! WebSocket（RFC 6455）：帧编解码、握手、双向帧 relay。
//!
//! - 严格帧校验：客户端→网关方向的帧**必须**带 mask（控制帧同样校验）；
//!   RSV 位非零（含未协商的 permessage-deflate）→ 1002；控制帧必须 FIN 且
//!   payload ≤ 125；未知 opcode → 1002；超限 → 1009；文本/close reason 走
//!   增量 UTF-8 校验（跨分片）→ 1007。
//! - relay 为帧级透明转发：逐帧读、逐帧写（写侧背压由 AsyncWrite 承担），
//!   ping/pong/close 原样跨网关传递；一侧 EOF → 半关闭对端写方向（1006 只
//!   记录为元数据，绝不上线传输）。
//! - 不协商 permessage-deflate：握手应答从不携带 `Sec-WebSocket-Extensions`；
//!   对端若仍发压缩帧，RSV1 校验按 1002 显式拒绝。
//!
//! 本 crate 不引入 tungstenite 系依赖；SHA-1 仅用于握手 Accept 计算
//! （RFC 6455 §1.3 规定算法）。

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use base64::Engine as _;
use bytes::{Bytes, BytesMut};
use http::{HeaderMap, StatusCode};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// RFC 6455 固定 GUID（§1.3）。
pub const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
/// 客户端握手规定的版本。
pub const WS_VERSION: &str = "13";

/// 单帧 payload 上限（默认 16 MiB；超出 → 1009）。
pub const MAX_FRAME_PAYLOAD: u64 = 16 * 1024 * 1024;
/// 单条重组消息上限（默认 32 MiB；超出 → 1009）。
pub const MAX_MESSAGE_BYTES: u64 = 32 * 1024 * 1024;

// 关闭码（RFC 6455 §7.4.1；1006 仅元数据使用，绝不上线传输）。
pub const CLOSE_NORMAL: u16 = 1000;
pub const CLOSE_GOING_AWAY: u16 = 1001;
pub const CLOSE_PROTOCOL_ERROR: u16 = 1002;
pub const CLOSE_INVALID_PAYLOAD: u16 = 1007;
pub const CLOSE_TOO_BIG: u16 = 1009;
pub const CLOSE_EOF_ABNORMAL: u16 = 1006;

/// RFC 6455 §1.3 示例：Accept = base64(SHA-1(key + GUID))。
#[must_use]
pub fn accept_key(client_key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(client_key.as_bytes());
    hasher.update(WS_GUID.as_bytes());
    let digest = hasher.finalize();
    base64::engine::general_purpose::STANDARD.encode(digest)
}

/// 生成客户端 Sec-WebSocket-Key（16 随机字节 → base64）。
#[must_use]
pub fn generate_client_key() -> String {
    let uuid = uuid::Uuid::new_v4();
    base64::engine::general_purpose::STANDARD.encode(uuid.as_bytes())
}

/// 帧类型（RFC 6455 §5.2 opcode）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opcode {
    Continuation,
    Text,
    Binary,
    Close,
    Ping,
    Pong,
}

impl Opcode {
    fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x0 => Some(Self::Continuation),
            0x1 => Some(Self::Text),
            0x2 => Some(Self::Binary),
            0x8 => Some(Self::Close),
            0x9 => Some(Self::Ping),
            0xA => Some(Self::Pong),
            _ => None,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Continuation => 0x0,
            Self::Text => 0x1,
            Self::Binary => 0x2,
            Self::Close => 0x8,
            Self::Ping => 0x9,
            Self::Pong => 0xA,
        }
    }

    fn is_control(self) -> bool {
        matches!(self, Self::Close | Self::Ping | Self::Pong)
    }
}

/// 帧级错误（携带应回送的 close code）。
#[derive(Debug)]
pub enum WsError {
    /// 对端 EOF（半关闭语义；上线语义 = 1006 但不上线传输）。
    Eof,
    /// 协议违规（应回送 close code）。
    Protocol(u16),
    /// 传输层 IO 失败。
    Io(std::io::Error),
}

impl std::fmt::Display for WsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eof => f.write_str("peer eof"),
            Self::Protocol(code) => write!(f, "websocket protocol error (close {code})"),
            Self::Io(err) => write!(f, "websocket io error: {err}"),
        }
    }
}

/// 一个已完整读取并校验的帧（payload 已 unmask）。
#[derive(Debug, Clone)]
pub struct Frame {
    pub fin: bool,
    pub opcode: Opcode,
    pub payload: Bytes,
}

impl Frame {
    /// close 帧 payload → (code, reason)；无 payload → (None, "")。
    #[must_use]
    pub fn close_parts(&self) -> (Option<u16>, &str) {
        if self.payload.len() >= 2 {
            let code = u16::from_be_bytes([self.payload[0], self.payload[1]]);
            let reason = std::str::from_utf8(&self.payload[2..]).unwrap_or("");
            (Some(code), reason)
        } else {
            (None, "")
        }
    }

    pub fn close(code: u16, reason: &str) -> Self {
        let mut payload = BytesMut::with_capacity(2 + reason.len());
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(reason.as_bytes());
        Self {
            fin: true,
            opcode: Opcode::Close,
            payload: payload.freeze(),
        }
    }

    pub fn pong(ping_payload: &[u8]) -> Self {
        Self {
            fin: true,
            opcode: Opcode::Pong,
            payload: Bytes::copy_from_slice(ping_payload),
        }
    }
}

/// 读取一个帧（`require_mask`：客户端→网关方向必须为 true）。
///
/// # Errors
/// EOF / 协议违规（RSV、未知 opcode、控制帧规则、超限、缺 mask）/ IO。
pub async fn read_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
    require_mask: bool,
    max_payload: u64,
) -> Result<Frame, WsError> {
    let mut head = [0u8; 2];
    read_exact_or_eof(stream, &mut head).await?;
    let fin = head[0] & 0x80 != 0;
    let rsv = head[0] & 0x70;
    let opcode_byte = head[0] & 0x0F;
    let masked = head[1] & 0x80 != 0;
    let len7 = head[1] & 0x7F;

    if rsv != 0 {
        // 含未协商扩展（如 permessage-deflate）的帧 → 显式 1002。
        return Err(WsError::Protocol(CLOSE_PROTOCOL_ERROR));
    }
    let opcode = Opcode::from_u8(opcode_byte).ok_or(WsError::Protocol(CLOSE_PROTOCOL_ERROR))?;

    let payload_len: u64 = match len7 {
        126 => {
            let mut ext = [0u8; 2];
            read_exact_or_eof(stream, &mut ext).await?;
            u16::from_be_bytes(ext) as u64
        }
        127 => {
            let mut ext = [0u8; 8];
            read_exact_or_eof(stream, &mut ext).await?;
            u64::from_be_bytes(ext)
        }
        len => len as u64,
    };
    if payload_len > max_payload {
        return Err(WsError::Protocol(CLOSE_TOO_BIG));
    }
    if opcode.is_control() {
        // 控制帧：必须 FIN 且 payload ≤ 125（RFC 6455 §5.5）。
        if !fin || payload_len > 125 {
            return Err(WsError::Protocol(CLOSE_PROTOCOL_ERROR));
        }
    }
    if require_mask != masked {
        // 客户端→网关帧必须 mask；网关→客户端帧必须不 mask（§5.1）。
        return Err(WsError::Protocol(CLOSE_PROTOCOL_ERROR));
    }

    let mask_key: Option<[u8; 4]> = if masked {
        let mut key = [0u8; 4];
        read_exact_or_eof(stream, &mut key).await?;
        Some(key)
    } else {
        None
    };

    let mut payload = vec![0u8; payload_len as usize];
    read_exact_or_eof(stream, &mut payload).await?;
    if let Some(key) = mask_key {
        mask_in_place(&mut payload, &key);
    }
    Ok(Frame {
        fin,
        opcode,
        payload: Bytes::from(payload),
    })
}

async fn read_exact_or_eof<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut [u8],
) -> Result<(), WsError> {
    match stream.read_exact(buf).await {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => Err(WsError::Eof),
        Err(err) => Err(WsError::Io(err)),
    }
}

/// 写一个帧（`mask`：网关→上游方向需要 client-style mask）。
///
/// # Errors
/// IO 失败。
pub async fn write_frame<S: AsyncWrite + Unpin>(
    stream: &mut S,
    frame: &Frame,
    mask: bool,
) -> Result<(), WsError> {
    let mut buf = BytesMut::with_capacity(frame.payload.len() + 14);
    let b0 = if frame.fin { 0x80u8 } else { 0 } | frame.opcode.to_u8();
    buf.extend_from_slice(&[b0, 0]);
    let mask_bit: u8 = if mask { 0x80 } else { 0 };
    let len = frame.payload.len() as u64;
    if len < 126 {
        buf[1] = mask_bit | len as u8;
    } else if len <= u64::from(u16::MAX) {
        buf[1] = mask_bit | 126;
        buf.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        buf[1] = mask_bit | 127;
        buf.extend_from_slice(&len.to_be_bytes());
    }
    if mask {
        let key: [u8; 4] = uuid::Uuid::new_v4().as_bytes()[..4]
            .try_into()
            .expect("uuid has ≥4 bytes");
        buf.extend_from_slice(&key);
        let mut masked = frame.payload.to_vec();
        mask_in_place(&mut masked, &key);
        buf.extend_from_slice(&masked);
    } else {
        buf.extend_from_slice(&frame.payload);
    }
    stream.write_all(&buf).await.map_err(WsError::Io)?;
    stream.flush().await.map_err(WsError::Io)
}

/// RFC 6455 掩码（原地；`key` 4 字节）。
fn mask_in_place(payload: &mut [u8], key: &[u8; 4]) {
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte ^= key[index % 4];
    }
}

/// 增量 UTF-8 校验器（跨分片文本消息 / close reason）。
#[derive(Debug, Default)]
pub struct Utf8Validator {
    in_seq: bool,
    total: u8,
    remaining: u8,
    first_lo: u8,
    first_hi: u8,
}

impl Utf8Validator {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// 喂入一段字节；非法序列返回 false（校验器随后状态未定义，调用方应弃用）。
    pub fn feed(&mut self, data: &[u8]) -> bool {
        for &byte in data {
            if !self.in_seq {
                match byte {
                    0x00..=0x7F => {}
                    0xC2..=0xDF => self.begin(1, 0x80, 0xBF),
                    0xE0 => self.begin(2, 0xA0, 0xBF),
                    0xE1..=0xEC | 0xEE..=0xEF => self.begin(2, 0x80, 0xBF),
                    0xED => self.begin(2, 0x80, 0x9F),
                    0xF0 => self.begin(3, 0x90, 0xBF),
                    0xF1..=0xF3 => self.begin(3, 0x80, 0xBF),
                    0xF4 => self.begin(3, 0x80, 0x8F),
                    _ => return false,
                }
            } else {
                let (lo, hi) = if self.remaining == self.total {
                    (self.first_lo, self.first_hi)
                } else {
                    (0x80, 0xBF)
                };
                if byte < lo || byte > hi {
                    return false;
                }
                self.remaining -= 1;
                if self.remaining == 0 {
                    self.in_seq = false;
                }
            }
        }
        true
    }

    /// 消息结尾：不得有未完结序列。
    pub fn finish(&self) -> bool {
        !self.in_seq
    }

    fn begin(&mut self, total: u8, first_lo: u8, first_hi: u8) {
        self.in_seq = true;
        self.total = total;
        self.remaining = total;
        self.first_lo = first_lo;
        self.first_hi = first_hi;
    }
}

// ---------------------------------------------------------------------
// 握手
// ---------------------------------------------------------------------

/// 服务端视角校验客户端 Upgrade 请求（返回 Sec-WebSocket-Key）。
///
/// # Errors
/// 缺 Upgrade/Connection token、版本 != 13、key 形状非法。
pub fn validate_client_handshake(headers: &HeaderMap) -> Result<String, WsHandshakeError> {
    let upgrade_ok = headers
        .get(http::header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("websocket"))
        });
    if !upgrade_ok {
        return Err(WsHandshakeError::MissingUpgrade);
    }
    let connection_ok = headers
        .get(http::header::CONNECTION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
        });
    if !connection_ok {
        return Err(WsHandshakeError::MissingConnectionUpgrade);
    }
    let version_ok = headers
        .get("sec-websocket-version")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == WS_VERSION);
    if !version_ok {
        return Err(WsHandshakeError::BadVersion);
    }
    let key = headers
        .get("sec-websocket-key")
        .and_then(|v| v.to_str().ok())
        .ok_or(WsHandshakeError::MissingKey)?;
    validate_client_key(key)?;
    Ok(key.trim().to_string())
}

/// 客户端 key 形状校验（base64(16 bytes)）。
fn validate_client_key(key: &str) -> Result<(), WsHandshakeError> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(key.trim())
        .map_err(|_| WsHandshakeError::BadKey)?;
    if decoded.len() != 16 {
        return Err(WsHandshakeError::BadKey);
    }
    Ok(())
}

/// 101 应答所需头（含 Sec-WebSocket-Accept；从不携带 extensions）。
#[must_use]
pub fn server_handshake_headers(client_key: &str) -> Vec<(&'static str, String)> {
    vec![
        (http::header::UPGRADE.as_str(), "websocket".to_string()),
        (http::header::CONNECTION.as_str(), "Upgrade".to_string()),
        ("sec-websocket-accept", accept_key(client_key.trim())),
    ]
}

/// 上游（server）应答校验：101 + Accept 匹配。
///
/// # Errors
/// 非 101 / Accept 不匹配 / 缺 Accept。
pub fn validate_upstream_handshake(
    status: StatusCode,
    headers: &HeaderMap,
    client_key: &str,
) -> Result<(), WsHandshakeError> {
    if status != StatusCode::SWITCHING_PROTOCOLS {
        return Err(WsHandshakeError::NotSwitching(status.as_u16()));
    }
    let expected = accept_key(client_key);
    let got = headers
        .get("sec-websocket-accept")
        .and_then(|v| v.to_str().ok())
        .ok_or(WsHandshakeError::BadAccept)?;
    if !constant_time_eq_str(got.trim(), &expected) {
        return Err(WsHandshakeError::BadAccept);
    }
    Ok(())
}

fn constant_time_eq_str(a: &str, b: &str) -> bool {
    crate::secret::constant_time_eq(a, b)
}

/// 从已建立的连接读取上游 101 应答头（到 `\r\n\r\n`；返回 (状态码, 头,
/// 头后多余字节)）。
///
/// # Errors
/// 头超限 / EOF / IO（[`GatewayError`]；调用方映射 502）。
pub async fn read_upgrade_head<S: AsyncRead + Unpin>(
    stream: &mut S,
    max_bytes: usize,
) -> crate::Result<(StatusCode, HeaderMap, Vec<u8>)> {
    let mut data = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    loop {
        if data.len() > max_bytes {
            return Err(crate::GatewayError::Upstream(
                "upgrade response head too large".to_string(),
            ));
        }
        let read = stream
            .read(&mut chunk)
            .await
            .map_err(crate::GatewayError::from)?;
        if read == 0 {
            return Err(crate::GatewayError::Upstream(
                "peer closed before upgrade response".to_string(),
            ));
        }
        data.extend_from_slice(&chunk[..read]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = &data[..pos];
            let extra = data[pos + 4..].to_vec();
            let mut lines = head.split(|b| *b == b'\n').map(|line| {
                let line = if line.last() == Some(&b'\r') {
                    &line[..line.len() - 1]
                } else {
                    line
                };
                String::from_utf8_lossy(line).to_string()
            });
            let status_line = lines.next().unwrap_or_default();
            let status = status_line
                .split(' ')
                .nth(1)
                .and_then(|code| code.parse::<u16>().ok())
                .map(|code| StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let mut headers = HeaderMap::new();
            for line in lines {
                if let Some((name, value)) = line.split_once(':')
                    && let (Ok(name), Ok(value)) = (
                        http::HeaderName::try_from(name.trim()),
                        http::HeaderValue::try_from(value.trim()),
                    )
                {
                    headers.append(name, value);
                }
            }
            return Ok((status, headers, extra));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WsHandshakeError {
    #[error("missing Upgrade: websocket header")]
    MissingUpgrade,
    #[error("missing Connection: Upgrade token")]
    MissingConnectionUpgrade,
    #[error("Sec-WebSocket-Version must be 13")]
    BadVersion,
    #[error("missing or invalid Sec-WebSocket-Key")]
    MissingKey,
    #[error("Sec-WebSocket-Key must be base64 of 16 bytes")]
    BadKey,
    #[error("upstream did not switch protocols (status {0})")]
    NotSwitching(u16),
    #[error("upstream Sec-WebSocket-Accept mismatch")]
    BadAccept,
}

/// 构造发往上游的客户端握手请求字节（`key` 由调用方生成并留存校验
/// Accept；`extra` 为客户端保留头——已清洗 hop-by-hop；`sec-websocket-key`/
/// `sec-websocket-version` 由本函数权威生成，extra 中的同名头剔除）。
#[must_use]
pub fn client_handshake_with_key(
    host_header: &str,
    path_and_query: &str,
    extra: &HeaderMap,
    key: &str,
) -> Vec<u8> {
    let mut head = String::new();
    head.push_str(&format!("GET {path_and_query} HTTP/1.1\r\n"));
    head.push_str(&format!("Host: {host_header}\r\n"));
    head.push_str("Upgrade: websocket\r\n");
    head.push_str("Connection: Upgrade\r\n");
    head.push_str(&format!("Sec-WebSocket-Key: {key}\r\n"));
    head.push_str(&format!("Sec-WebSocket-Version: {WS_VERSION}\r\n"));
    for (name, value) in extra {
        let lowered = name.as_str().to_ascii_lowercase();
        if lowered == "sec-websocket-key" || lowered == "sec-websocket-version" {
            continue;
        }
        if let Ok(value) = value.to_str() {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    head.push_str("\r\n");
    head.into_bytes()
}

// ---------------------------------------------------------------------
// 双向帧 relay
// ---------------------------------------------------------------------

/// relay 结束原因（元数据；不含任何 payload）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsRelayOutcome {
    /// 收到并转发 close（携带观测到的 code）。
    Closed(Option<u16>),
    /// 一侧 EOF（语义 1006；对端写方向已半关闭）。
    PeerEof,
    /// 协议违规（携带回送的 close code）。
    Protocol(u16),
    /// 传输层失败。
    Io,
}

/// relay 统计（仅字节数与结束原因）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsRelayResult {
    pub client_to_upstream: u64,
    pub upstream_to_client: u64,
    pub outcome: WsRelayOutcome,
}

/// 双向帧 relay：逐帧读、逐帧写（写侧背压由 AsyncWrite 承担）。
///
/// - client 方向的帧必须 mask，upstream 方向的帧必须不 mask（§5.1）；
/// - ping/pong/close 帧级透明转发（peer 端点按 RFC 应答）；
/// - close 从一侧到达 → 转发给对端后该方向结束，对端的 close 回执经另一
///   方向转发后自然收尾；
/// - 一侧 EOF（无 close 帧）→ 半关闭对端写方向（1006 只存在于元数据）；
/// - 一侧协议违规 → 向两侧显式回送 close(code) 并终止两腿。
pub async fn relay_ws_frames<A, B>(client: A, upstream: B) -> WsRelayResult
where
    A: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (client_read, client_write) = tokio::io::split(client);
    let (upstream_read, upstream_write) = tokio::io::split(upstream);

    let up_bytes = Arc::new(AtomicU64::new(0));
    let down_bytes = Arc::new(AtomicU64::new(0));
    // 违规信号：X 方向违规 → 对端 pump 收到 code，把 close(code) 写给 X。
    let (violate_client_tx, violate_client_rx) = tokio::sync::mpsc::channel::<u16>(1);
    let (violate_upstream_tx, violate_upstream_rx) = tokio::sync::mpsc::channel::<u16>(1);

    let up_exit = Arc::new(std::sync::Mutex::new(None::<DirectionExit>));
    let down_exit = Arc::new(std::sync::Mutex::new(None::<DirectionExit>));

    let pump_up = tokio::spawn(pump_direction(
        client_read,
        upstream_write,
        true,
        Arc::clone(&up_bytes),
        Arc::clone(&up_exit),
        violate_upstream_tx,
        violate_client_rx,
    ));
    let pump_down = tokio::spawn(pump_direction(
        upstream_read,
        client_write,
        false,
        Arc::clone(&down_bytes),
        Arc::clone(&down_exit),
        violate_client_tx,
        violate_upstream_rx,
    ));

    // 任一腿结束都由级联（EOF/写失败/违规 close）带动另一腿终止。
    let _ = tokio::join!(pump_up, pump_down);

    let up = *up_exit.lock().expect("ws exit lock");
    let down = *down_exit.lock().expect("ws exit lock");
    let outcome = merge_outcomes(up, down);
    WsRelayResult {
        client_to_upstream: up_bytes.load(Ordering::Relaxed),
        upstream_to_client: down_bytes.load(Ordering::Relaxed),
        outcome,
    }
}

#[derive(Debug, Clone, Copy)]
enum DirectionExit {
    Closed(Option<u16>),
    Eof,
    Protocol(u16),
    Io,
}

fn merge_outcomes(up: Option<DirectionExit>, down: Option<DirectionExit>) -> WsRelayOutcome {
    use DirectionExit::{Closed, Eof, Protocol};
    for exit in [up, down] {
        if let Some(Protocol(code)) = exit {
            return WsRelayOutcome::Protocol(code);
        }
    }
    for exit in [up, down] {
        if let Some(Closed(code)) = exit {
            return WsRelayOutcome::Closed(code);
        }
    }
    if matches!(up, Some(Eof)) || matches!(down, Some(Eof)) {
        return WsRelayOutcome::PeerEof;
    }
    WsRelayOutcome::Io
}

/// 单方向 pump：从 `reader` 读帧（校验）→ 写给 `writer`。
///
/// `expect_mask`：client→upstream 方向读到的帧必须 mask（写给 upstream 时
/// 重新 mask）；upstream→client 方向必须不 mask（写给 client 时不 mask）。
/// `violate_peer_tx`：本方向检测到违规时通知对端 pump（对端把 close(code)
/// 写回违规方）。`violate_own_rx`：对端检测到违规时本 pump 把 close(code)
/// 写给自己的 writer 并退出。
async fn pump_direction<R, W>(
    mut reader: R,
    mut writer: W,
    expect_mask: bool,
    bytes: Arc<AtomicU64>,
    exit_cell: Arc<std::sync::Mutex<Option<DirectionExit>>>,
    violate_peer_tx: tokio::sync::mpsc::Sender<u16>,
    mut violate_own_rx: tokio::sync::mpsc::Receiver<u16>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let finish = |cell: &Arc<std::sync::Mutex<Option<DirectionExit>>>, value: DirectionExit| {
        if let Ok(mut guard) = cell.lock()
            && guard.is_none()
        {
            *guard = Some(value);
        }
    };
    let mut track = MessageTrack::default();
    // 写方向 mask 与读方向要求一致：client→upstream 方向读到的帧带 mask，
    // 写给 upstream 的帧同样要 mask（本网关扮演 client）；反之亦然。
    let mask_out = expect_mask;
    // 对端 pump 退出后其 sender 被丢弃 → recv() 恒 None；置位后不再轮询该
    // 通道（否则 biased select 会饿死 read_frame）。
    let mut peer_gone = false;
    loop {
        tokio::select! {
            biased;
            code = async {
                if peer_gone {
                    std::future::pending::<Option<u16>>().await
                } else {
                    violate_own_rx.recv().await
                }
            } => {
                match code {
                    // 对端方向违规：把 close(code) 写给本方向的写端（即违规
                    // 方的写半）并退出。
                    Some(code) => {
                        let _ = write_frame(&mut writer, &Frame::close(code, ""), mask_out).await;
                        let _ = writer.shutdown().await;
                        finish(&exit_cell, DirectionExit::Protocol(code));
                        return;
                    }
                    None => peer_gone = true,
                }
            }
            frame = read_frame(&mut reader, expect_mask, MAX_FRAME_PAYLOAD) => {
                let frame = match frame {
                    Ok(frame) => frame,
                    Err(WsError::Eof) => {
                        // 半关闭：shutdown 对端写方向，级联结束另一 pump。
                        let _ = writer.shutdown().await;
                        finish(&exit_cell, DirectionExit::Eof);
                        return;
                    }
                    Err(WsError::Io(_)) => {
                        let _ = writer.shutdown().await;
                        finish(&exit_cell, DirectionExit::Io);
                        return;
                    }
                    Err(WsError::Protocol(code)) => {
                        // 违规方 = reader 侧。writer 是对端写半：
                        // 1) close(code) 写给对端（显式告知）；
                        // 2) 违规方的 close(code) 由对端 pump 经
                        //    violate_own_rx 写回。
                        let _ = write_frame(&mut writer, &Frame::close(code, ""), mask_out).await;
                        let _ = writer.shutdown().await;
                        let _ = violate_peer_tx.send(code).await;
                        finish(&exit_cell, DirectionExit::Protocol(code));
                        return;
                    }
                };
                // 文本/分片/超限校验（违规同样走两腿显式关闭）。
                if let Err(code) = track.absorb(&frame) {
                    let _ = write_frame(&mut writer, &Frame::close(code, ""), mask_out).await;
                    let _ = writer.shutdown().await;
                    let _ = violate_peer_tx.send(code).await;
                    finish(&exit_cell, DirectionExit::Protocol(code));
                    return;
                }
                let payload_len = frame.payload.len() as u64;
                bytes.fetch_add(payload_len, Ordering::Relaxed);
                match frame.opcode {
                    Opcode::Close => {
                        let _ = write_frame(&mut writer, &frame, mask_out).await;
                        let _ = writer.shutdown().await;
                        let (code, _) = frame.close_parts();
                        finish(&exit_cell, DirectionExit::Closed(code));
                        return;
                    }
                    _ => {
                        if write_frame(&mut writer, &frame, mask_out).await.is_err() {
                            let _ = writer.shutdown().await;
                            finish(&exit_cell, DirectionExit::Io);
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// 逐方向的消息状态机（分片重组 + UTF-8 + 消息上限；不含 payload 内容留存）。
#[derive(Debug, Default)]
struct MessageTrack {
    kind: Option<MessageKind>,
    utf8: Utf8Validator,
    bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MessageKind {
    Text,
    Binary,
}

impl MessageTrack {
    /// 校验一帧；违规返回应回送的 close code。
    fn absorb(&mut self, frame: &Frame) -> Result<(), u16> {
        match frame.opcode {
            Opcode::Close => {
                // close reason 必须是合法 UTF-8（RFC 6455 §7.4.1）。
                let (_, reason) = frame.close_parts();
                if frame.payload.len() >= 2 && std::str::from_utf8(reason.as_bytes()).is_err() {
                    return Err(CLOSE_INVALID_PAYLOAD);
                }
                Ok(())
            }
            Opcode::Ping | Opcode::Pong => Ok(()),
            Opcode::Text => {
                if self.kind.is_some() {
                    return Err(CLOSE_PROTOCOL_ERROR);
                }
                self.start(MessageKind::Text, frame)?;
                self.utf8.reset();
                if !self.utf8.feed(&frame.payload) {
                    return Err(CLOSE_INVALID_PAYLOAD);
                }
                if frame.fin {
                    self.end()?;
                }
                Ok(())
            }
            Opcode::Binary => {
                if self.kind.is_some() {
                    return Err(CLOSE_PROTOCOL_ERROR);
                }
                self.start(MessageKind::Binary, frame)?;
                if frame.fin {
                    self.end()?;
                }
                Ok(())
            }
            Opcode::Continuation => match self.kind {
                None => Err(CLOSE_PROTOCOL_ERROR),
                Some(kind) => {
                    self.bytes = self.bytes.saturating_add(frame.payload.len() as u64);
                    if self.bytes > MAX_MESSAGE_BYTES {
                        return Err(CLOSE_TOO_BIG);
                    }
                    if kind == MessageKind::Text && !self.utf8.feed(&frame.payload) {
                        return Err(CLOSE_INVALID_PAYLOAD);
                    }
                    if frame.fin {
                        self.end()?;
                    }
                    Ok(())
                }
            },
        }
    }

    fn start(&mut self, kind: MessageKind, frame: &Frame) -> Result<(), u16> {
        self.kind = Some(kind);
        self.bytes = frame.payload.len() as u64;
        if self.bytes > MAX_MESSAGE_BYTES {
            return Err(CLOSE_TOO_BIG);
        }
        Ok(())
    }

    fn end(&mut self) -> Result<(), u16> {
        if self.kind == Some(MessageKind::Text) && !self.utf8.finish() {
            self.kind = None;
            return Err(CLOSE_INVALID_PAYLOAD);
        }
        self.kind = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_key_matches_rfc6455_example() {
        // RFC 6455 §1.3 固定示例。
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn generated_client_keys_are_16_bytes_base64() {
        for _ in 0..8 {
            let key = generate_client_key();
            validate_client_key(&key).expect("generated key valid");
        }
        assert!(validate_client_key("short").is_err());
        // 长度不对（10 bytes）的 base64 key 拒绝。
        assert!(validate_client_key("AAAAAAAAAAAAAA==").is_err());
    }

    // -- 帧编解码 -------------------------------------------------------

    async fn roundtrip(fin: bool, opcode: Opcode, payload: &[u8]) {
        let frame = Frame {
            fin,
            opcode,
            payload: Bytes::copy_from_slice(payload),
        };
        let mut wire = std::io::Cursor::new(Vec::new());
        write_frame(&mut wire, &frame, true).await.unwrap();
        let data = wire.into_inner();
        let mut reader = std::io::Cursor::new(data);
        let parsed = read_frame(&mut reader, true, MAX_FRAME_PAYLOAD)
            .await
            .unwrap();
        assert_eq!(parsed.fin, fin);
        assert_eq!(parsed.opcode, opcode);
        assert_eq!(parsed.payload.as_ref(), payload);
    }

    #[tokio::test]
    async fn frame_roundtrip_masked() {
        roundtrip(true, Opcode::Text, b"hello").await;
        roundtrip(true, Opcode::Binary, &[0u8, 1, 2, 255]).await;
        roundtrip(false, Opcode::Text, b"fragment").await;
        roundtrip(true, Opcode::Ping, b"ping!").await;
        roundtrip(true, Opcode::Pong, b"").await;
    }

    #[tokio::test]
    async fn extended_length_frames_roundtrip() {
        let payload = vec![b'x'; 70_000]; // 126/127 扩展长度路径
        roundtrip(true, Opcode::Binary, &payload).await;
    }

    #[tokio::test]
    async fn unmasked_client_frame_is_protocol_error() {
        let frame = Frame {
            fin: true,
            opcode: Opcode::Text,
            payload: Bytes::from_static(b"nomask"),
        };
        let mut wire = std::io::Cursor::new(Vec::new());
        write_frame(&mut wire, &frame, false).await.unwrap();
        let mut reader = std::io::Cursor::new(wire.into_inner());
        let err = read_frame(&mut reader, true, MAX_FRAME_PAYLOAD)
            .await
            .unwrap_err();
        assert!(
            matches!(err, WsError::Protocol(CLOSE_PROTOCOL_ERROR)),
            "{err}"
        );
    }

    #[tokio::test]
    async fn masked_frame_rejected_in_server_direction() {
        let frame = Frame {
            fin: true,
            opcode: Opcode::Text,
            payload: Bytes::from_static(b"upstream data"),
        };
        let mut wire = std::io::Cursor::new(Vec::new());
        write_frame(&mut wire, &frame, true).await.unwrap();
        let mut reader = std::io::Cursor::new(wire.into_inner());
        let err = read_frame(&mut reader, false, MAX_FRAME_PAYLOAD)
            .await
            .unwrap_err();
        assert!(
            matches!(err, WsError::Protocol(CLOSE_PROTOCOL_ERROR)),
            "{err}"
        );
    }

    #[tokio::test]
    async fn oversize_frame_is_1009() {
        // 宣告超大长度（不真写 payload——长度检查在读 payload 前）。
        let mut wire = vec![0x82u8, 0x80 | 127];
        wire.extend_from_slice(&((MAX_FRAME_PAYLOAD + 1u64).to_be_bytes()));
        let mut reader = std::io::Cursor::new(wire);
        let err = read_frame(&mut reader, true, MAX_FRAME_PAYLOAD)
            .await
            .unwrap_err();
        assert!(matches!(err, WsError::Protocol(CLOSE_TOO_BIG)), "{err}");
    }

    #[tokio::test]
    async fn fragmented_control_frame_is_protocol_error() {
        // ping with FIN=0。
        let wire = vec![0x09u8, 0x81, b'a'];
        let mut reader = std::io::Cursor::new(wire);
        let err = read_frame(&mut reader, false, MAX_FRAME_PAYLOAD)
            .await
            .unwrap_err();
        assert!(
            matches!(err, WsError::Protocol(CLOSE_PROTOCOL_ERROR)),
            "{err}"
        );
    }

    #[tokio::test]
    async fn control_frame_over_125_is_protocol_error() {
        let mut wire = vec![0x89u8, 126];
        wire.extend_from_slice(&200u16.to_be_bytes());
        let mut reader = std::io::Cursor::new(wire);
        let err = read_frame(&mut reader, false, MAX_FRAME_PAYLOAD)
            .await
            .unwrap_err();
        assert!(
            matches!(err, WsError::Protocol(CLOSE_PROTOCOL_ERROR)),
            "{err}"
        );
    }

    #[tokio::test]
    async fn rsv_bits_are_protocol_error() {
        // RSV1 置位（未协商的 permessage-deflate 尝试）。
        let wire = vec![0xC1u8, 0x85, 1, 2, 3, 4, 5, 6, 7];
        let mut reader = std::io::Cursor::new(wire);
        let err = read_frame(&mut reader, true, MAX_FRAME_PAYLOAD)
            .await
            .unwrap_err();
        assert!(
            matches!(err, WsError::Protocol(CLOSE_PROTOCOL_ERROR)),
            "{err}"
        );
    }

    #[tokio::test]
    async fn unknown_opcode_is_protocol_error() {
        let wire = vec![0x83u8, 0x80, 1, 2, 3, 4, 0]; // opcode 0x3 masked
        let mut reader = std::io::Cursor::new(wire);
        let err = read_frame(&mut reader, true, MAX_FRAME_PAYLOAD)
            .await
            .unwrap_err();
        assert!(
            matches!(err, WsError::Protocol(CLOSE_PROTOCOL_ERROR)),
            "{err}"
        );
    }

    #[tokio::test]
    async fn close_frame_parts_round_trip() {
        let frame = Frame::close(CLOSE_NORMAL, "bye");
        assert_eq!(frame.close_parts(), (Some(CLOSE_NORMAL), "bye"));
        let empty = Frame {
            fin: true,
            opcode: Opcode::Close,
            payload: Bytes::new(),
        };
        assert_eq!(empty.close_parts(), (None, ""));
    }

    // -- UTF-8 ----------------------------------------------------------

    #[test]
    fn utf8_validator_accepts_valid_and_split_sequences() {
        let text = "héllo 🎉 world";
        let mut validator = Utf8Validator::default();
        assert!(validator.feed(text.as_bytes()));
        assert!(validator.finish());

        // 逐字节喂入（多字节序列跨调用分割）。
        let mut validator = Utf8Validator::default();
        for byte in "🎉fest".as_bytes() {
            assert!(validator.feed(std::slice::from_ref(byte)));
        }
        assert!(validator.finish());
    }

    #[test]
    fn utf8_validator_rejects_invalid_sequences() {
        let cases: &[&[u8]] = &[
            &[0xFF],
            &[0xC0, 0xAF],             // overlong
            &[0xE0, 0x80, 0x80],       // overlong
            &[0xED, 0xA0, 0x80],       // surrogate
            &[0xF4, 0x90, 0x80, 0x80], // > U+10FFFF
            &[0x80],                   // stray continuation
        ];
        for case in cases {
            let mut validator = Utf8Validator::default();
            assert!(!validator.feed(case), "must reject {case:?}");
        }
        // 未完结序列 finish 失败。
        let mut validator = Utf8Validator::default();
        assert!(validator.feed(&[0xC3]));
        assert!(!validator.finish());
    }

    // -- 握手 -----------------------------------------------------------

    #[test]
    fn client_handshake_validation() {
        let mut headers = HeaderMap::new();
        headers.insert(http::header::UPGRADE, "websocket".parse().unwrap());
        headers.insert(
            http::header::CONNECTION,
            "keep-alive, Upgrade".parse().unwrap(),
        );
        headers.insert("sec-websocket-version", "13".parse().unwrap());
        headers.insert(
            "sec-websocket-key",
            "dGhlIHNhbXBsZSBub25jZQ==".parse().unwrap(),
        );
        let key = validate_client_handshake(&headers).unwrap();
        assert_eq!(key, "dGhlIHNhbXBsZSBub25jZQ==");

        // 缺 key。
        let mut no_key = headers.clone();
        no_key.remove("sec-websocket-key");
        assert_eq!(
            validate_client_handshake(&no_key),
            Err(WsHandshakeError::MissingKey)
        );
        // 坏版本。
        let mut bad_version = headers.clone();
        bad_version.insert("sec-websocket-version", "8".parse().unwrap());
        assert_eq!(
            validate_client_handshake(&bad_version),
            Err(WsHandshakeError::BadVersion)
        );
        // 坏 key 形状。
        let mut bad_key = headers.clone();
        bad_key.insert("sec-websocket-key", "not-base64!!".parse().unwrap());
        assert_eq!(
            validate_client_handshake(&bad_key),
            Err(WsHandshakeError::BadKey)
        );
        // 无 Upgrade。
        let mut no_upgrade = headers.clone();
        no_upgrade.remove(http::header::UPGRADE);
        assert_eq!(
            validate_client_handshake(&no_upgrade),
            Err(WsHandshakeError::MissingUpgrade)
        );
    }

    #[test]
    fn server_handshake_headers_never_negotiate_extensions() {
        let headers = server_handshake_headers("dGhlIHNhbXBsZSBub25jZQ==");
        let accept = headers
            .iter()
            .find(|(name, _)| *name == "sec-websocket-accept")
            .map(|(_, value)| value.clone())
            .unwrap();
        assert_eq!(accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        assert!(
            !headers
                .iter()
                .any(|(name, _)| name.to_ascii_lowercase().starts_with("sec-websocket-ext")),
            "permessage-deflate must never be negotiated"
        );
    }

    #[test]
    fn upstream_handshake_validation() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let mut headers = HeaderMap::new();
        headers.insert("sec-websocket-accept", accept_key(key).parse().unwrap());
        validate_upstream_handshake(StatusCode::SWITCHING_PROTOCOLS, &headers, key).unwrap();
        assert!(matches!(
            validate_upstream_handshake(StatusCode::OK, &headers, key),
            Err(WsHandshakeError::NotSwitching(200))
        ));
        let mut wrong = HeaderMap::new();
        wrong.insert("sec-websocket-accept", "bogus".parse().unwrap());
        assert_eq!(
            validate_upstream_handshake(StatusCode::SWITCHING_PROTOCOLS, &wrong, key),
            Err(WsHandshakeError::BadAccept)
        );
    }

    #[test]
    fn client_handshake_bytes_shape() {
        let key = generate_client_key();
        let mut extra = HeaderMap::new();
        extra.insert("sec-websocket-protocol", "realtime".parse().unwrap());
        extra.insert("authorization", "Bearer secret".parse().unwrap());
        extra.insert("sec-websocket-version", "8".parse().unwrap());
        let bytes = client_handshake_with_key("origin.example:443", "/ws?x=1", &extra, &key);
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("GET /ws?x=1 HTTP/1.1\r\n"));
        assert!(text.contains("Host: origin.example:443\r\n"));
        assert!(text.contains(&format!("Sec-WebSocket-Key: {key}\r\n")));
        assert!(text.contains("Sec-WebSocket-Version: 13\r\n"));
        // http::HeaderName 输出恒小写（HTTP/1.1 头名大小写不敏感）。
        let lowered = text.to_ascii_lowercase();
        assert!(lowered.contains("sec-websocket-protocol: realtime\r\n"));
        assert!(lowered.contains("authorization: bearer secret\r\n"));
        assert!(text.ends_with("\r\n\r\n"));
        // 版本/key 由本函数权威生成，extra 中的旧值被剔除。
        assert!(!text.contains("Version: 8"));
    }
}
