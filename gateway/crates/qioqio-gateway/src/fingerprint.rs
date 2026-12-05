//! Frontend 入站 TLS ClientHello 被动只读采集器与有界连接指纹缓存。
//!
//! 严格约束：
//! - 仅以只读方式观察 `poll_read` 返回的明文 ClientHello 记录，绝不篡改或延迟任意字节；
//! - 使用有界 FIFO/容量上限（默认 `DEFAULT_CAPACITY = 4096`）按 `connection_id` 关联到
//!   同一 TLS 连接上的多条 HTTP/2 / Keep-Alive 请求；
//! - 不落盘原始 TLS 握手字节，只保留结构化元数据 [`IngressTlsInfo`]。

use std::{
    collections::{HashMap, VecDeque},
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use qioqio_capture::tls_fingerprint::{ClientHelloAssembler, TlsCaptureStatus, non_tls_info};
use qioqio_contract::IngressTlsInfo;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    time::Instant,
};

/// 连接级 ClientHello 指纹存储上限（防止长驻服务内存无限增长）。
pub const DEFAULT_FINGERPRINT_STORE_CAPACITY: usize = 4096;
/// 入站 ClientHello 重组观察软超时（超期后不再继续解析，已透传字节不受影响）。
pub const DEFAULT_HANDSHAKE_OBSERVE_TIMEOUT: Duration = Duration::from_secs(2);

#[must_use]
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Default)]
struct RingState {
    entries: HashMap<String, IngressTlsInfo>,
    order: VecDeque<String>,
}

/// 按 `connection_id` 索引的有界并发连接指纹表（供 Frontend 写入、MITM 多路请求读取）。
#[derive(Debug)]
pub struct ConnectionFingerprintStore {
    capacity: usize,
    state: Mutex<RingState>,
}

impl Default for ConnectionFingerprintStore {
    fn default() -> Self {
        Self::new(DEFAULT_FINGERPRINT_STORE_CAPACITY)
    }
}

impl ConnectionFingerprintStore {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(RingState::default()),
        }
    }

    pub fn insert(&self, connection_id: String, info: IngressTlsInfo) {
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        if let std::collections::hash_map::Entry::Occupied(mut entry) =
            guard.entries.entry(connection_id.clone())
        {
            entry.insert(info);
            return;
        }
        while guard.entries.len() >= self.capacity {
            if let Some(oldest) = guard.order.pop_front() {
                guard.entries.remove(&oldest);
            } else {
                break;
            }
        }
        guard.entries.insert(connection_id.clone(), info);
        guard.order.push_back(connection_id);
    }

    #[must_use]
    pub fn get(&self, connection_id: &str) -> Option<IngressTlsInfo> {
        self.state
            .lock()
            .ok()
            .and_then(|guard| guard.entries.get(connection_id).cloned())
    }

    pub fn remove(&self, connection_id: &str) {
        if let Ok(mut guard) = self.state.lock()
            && guard.entries.remove(connection_id).is_some()
        {
            guard.order.retain(|id| id != connection_id);
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.state.lock().map(|g| g.entries.len()).unwrap_or(0)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 包装在 Frontend `CONNECT` 升级后的客户端流上的零修改被动 Tap。
pub struct ClientHelloTapStream<S> {
    inner: S,
    connection_id: String,
    capture_point: &'static str,
    store: Option<Arc<ConnectionFingerprintStore>>,
    assembler: ClientHelloAssembler,
    deadline: Option<Instant>,
    observe_timeout: Duration,
    finalized: Option<IngressTlsInfo>,
}

impl<S> ClientHelloTapStream<S> {
    #[must_use]
    pub fn new(
        inner: S,
        connection_id: String,
        capture_point: &'static str,
        store: Option<Arc<ConnectionFingerprintStore>>,
    ) -> Self {
        Self {
            inner,
            connection_id,
            capture_point,
            store,
            assembler: ClientHelloAssembler::new(),
            deadline: None,
            observe_timeout: DEFAULT_HANDSHAKE_OBSERVE_TIMEOUT,
            finalized: None,
        }
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.observe_timeout = timeout;
        self
    }

    #[must_use]
    pub fn observation(&self) -> Option<&IngressTlsInfo> {
        self.finalized.as_ref()
    }

    /// 连接结束时收口（若尚未凑齐完整 ClientHello，诚实落盘 `incomplete`）。
    pub fn finalize_on_close(&mut self) -> IngressTlsInfo {
        self.finalize_with(TlsCaptureStatus::Incomplete)
    }

    fn finalize_with(&mut self, status: TlsCaptureStatus) -> IngressTlsInfo {
        if let Some(info) = &self.finalized {
            return info.clone();
        }
        let info = self
            .assembler
            .finish_incomplete(status, self.capture_point, now_unix_ms());
        self.store_result(&info);
        self.finalized = Some(info.clone());
        info
    }

    fn store_result(&self, info: &IngressTlsInfo) {
        if let Some(store) = &self.store {
            store.insert(self.connection_id.clone(), info.clone());
        }
    }
}

impl<S> Drop for ClientHelloTapStream<S> {
    fn drop(&mut self) {
        if self.finalized.is_none() {
            let _ = self.finalize_with(TlsCaptureStatus::Incomplete);
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for ClientHelloTapStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let res = Pin::new(&mut this.inner).poll_read(cx, buf);
        if this.finalized.is_none()
            && let Poll::Ready(ready) = &res
        {
            match ready {
                Ok(()) => {
                    let after = buf.filled().len();
                    if after == before {
                        let _ = this.finalize_with(TlsCaptureStatus::Incomplete);
                    } else {
                        let now = Instant::now();
                        let observe_timeout = this.observe_timeout;
                        let deadline = *this.deadline.get_or_insert_with(|| now + observe_timeout);
                        if now > deadline {
                            let _ = this.finalize_with(TlsCaptureStatus::Timeout);
                        } else {
                            let chunk = &buf.filled()[before..after];
                            let capture_point = this.capture_point;
                            if let Some(info) =
                                this.assembler.push(chunk, capture_point, now_unix_ms())
                            {
                                this.store_result(&info);
                                this.finalized = Some(info);
                            }
                        }
                    }
                }
                Err(_) => {
                    let _ = this.finalize_with(TlsCaptureStatus::Incomplete);
                }
            }
        }
        res
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for ClientHelloTapStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }
}

/// 针对纯明文 HTTP 请求写入诚实 `not_tls` 观测，避免伪造缺失指纹。
pub fn record_plain_http_not_tls(
    store: Option<&Arc<ConnectionFingerprintStore>>,
    connection_id: &str,
) {
    if let Some(store) = store {
        store.insert(
            connection_id.to_string(),
            non_tls_info("frontend_http", now_unix_ms()),
        );
    }
}
