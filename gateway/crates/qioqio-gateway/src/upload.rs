//! 大文件上传分流、Content-Type 捕获门控、溢写磁盘与零缓冲流式直通。
//!
//! 职责：
//! - Pre-body 判定：区分「必须解析/改写 model 的 LLM JSON 请求」与「大文件
//!   上传/二进制/非 JSON 请求」；
//! - Fast-Path：`RequestTapBody` 在 O(1) 内存流式透传的同时仅统计字节数并按
//!   `Content-Type` 门控捕获文本正文（二进制跳过，`binary_omitted = true`）；
//! - Inspected Path：`collect_or_spill` 在 ≤ `in_memory_inspect_bytes` 时留内存，
//!   超阈值自动溢写 `0600` 临时 `.spool` 文件（Drop 时自动删除），并流式拼接
//!   局部改写后的 JSON，彻底消除整树 DOM 与多份大拷贝。

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use http_body_util::BodyExt;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::Incoming;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::body::{LimitBody, is_body_limit_error};
use crate::forward::{BoxBody, BoxError, ForwardError};
use crate::json_model::{ModelRewritePlan, ScanResult, StreamingModelScanner, rewrite_model_bytes};

const SPOOL_READ_CHUNK: usize = 64 * 1024;

/// 提取 `Content-Type` 主 MIME 类型（去掉 `; charset=...` 等参数并小写化）。
#[must_use]
pub fn normalized_mime(content_type: Option<&str>) -> Option<String> {
    let raw = content_type?;
    let mime = raw.split(';').next()?.trim().to_ascii_lowercase();
    if mime.is_empty() { None } else { Some(mime) }
}

/// 是否为适合按文本捕获正文的 `Content-Type`。
///
/// 二进制大文件（`multipart/*`、`application/octet-stream`、`image/*`、
/// `audio/*`、`video/*`、`application/pdf` 等）返回 `false`；缺省 `None`
/// 返回 `true`（在读取首块时再做二进制字节嗅探兜底）。
#[must_use]
pub fn is_text_like_content_type(content_type: Option<&str>) -> bool {
    let Some(mime) = normalized_mime(content_type) else {
        return true;
    };
    mime.starts_with("text/")
        || mime == "application/json"
        || mime.ends_with("+json")
        || mime == "application/xml"
        || mime.ends_with("+xml")
        || mime == "application/x-www-form-urlencoded"
        || mime == "application/javascript"
        || mime == "application/ecmascript"
        || mime == "application/graphql"
}

/// 是否为需要检查顶层 `model` 的 JSON 请求类型。
///
/// `multipart/form-data`、`application/octet-stream`、音视频与图片上传明确返回
/// `false`（直接走零缓冲流式 Fast-Path）。
#[must_use]
pub fn is_json_content_type(content_type: Option<&str>) -> bool {
    let Some(mime) = normalized_mime(content_type) else {
        return true;
    };
    mime == "application/json" || mime.ends_with("+json") || mime == "text/json"
}

/// 缺省 `Content-Type` 时的首块二进制快速嗅探（NUL 字节或常见二进制魔数）。
#[must_use]
pub fn looks_like_binary(chunk: &[u8]) -> bool {
    let probe = &chunk[..chunk.len().min(512)];
    if probe.contains(&0) {
        return true;
    }
    probe.starts_with(b"%PDF-")
        || probe.starts_with(b"\x89PNG\r\n\x1a\n")
        || probe.starts_with(b"\xff\xd8\xff")
        || probe.starts_with(b"GIF87a")
        || probe.starts_with(b"GIF89a")
        || probe.starts_with(b"PK\x03\x04")
        || probe.starts_with(b"\x1f\x8b")
}

#[derive(Debug)]
struct RequestTapInner {
    cap: Option<usize>,
    sniff_binary: bool,
    buf: Vec<u8>,
}

/// 流式透传路径的请求体观测快照。
#[derive(Debug, Clone, Default)]
pub struct RequestTapSnapshot {
    pub bytes_to_upstream: u64,
    pub body: Option<String>,
    pub truncated: bool,
    pub binary_omitted: bool,
}

/// Fast-Path 请求体观测状态（响应侧 `TapMutable::finish` 读取最终计数与文本预览）。
#[derive(Debug)]
pub struct RequestTapState {
    bytes_sent: AtomicU64,
    binary_omitted: AtomicBool,
    truncated: AtomicBool,
    capture_done: AtomicBool,
    inner: Mutex<RequestTapInner>,
}

impl RequestTapState {
    /// 构造请求侧流式观测状态。
    #[must_use]
    pub fn new(capture_cap: Option<usize>, content_type: Option<&str>) -> Arc<Self> {
        let is_text = is_text_like_content_type(content_type);
        let (cap, binary_omitted, capture_done) = match capture_cap {
            None => (None, false, true),
            Some(_) if !is_text => (None, true, true),
            Some(c) => (Some(c), false, false),
        };
        Arc::new(Self {
            bytes_sent: AtomicU64::new(0),
            binary_omitted: AtomicBool::new(binary_omitted),
            truncated: AtomicBool::new(false),
            capture_done: AtomicBool::new(capture_done),
            inner: Mutex::new(RequestTapInner {
                cap,
                sniff_binary: content_type.is_none(),
                buf: cap
                    .map(|c| Vec::with_capacity(c.min(8 * 1024)))
                    .unwrap_or_default(),
            }),
        })
    }

    fn absorb(&self, data: &[u8]) {
        self.bytes_sent
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        if self.capture_done.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut inner) = self.inner.lock() {
            let Some(cap) = inner.cap else {
                self.capture_done.store(true, Ordering::Relaxed);
                return;
            };
            if inner.sniff_binary && inner.buf.is_empty() && looks_like_binary(data) {
                inner.cap = None;
                self.binary_omitted.store(true, Ordering::Relaxed);
                self.capture_done.store(true, Ordering::Relaxed);
                return;
            }
            inner.sniff_binary = false;
            let remaining = cap.saturating_sub(inner.buf.len());
            if remaining == 0 {
                self.truncated.store(true, Ordering::Relaxed);
                self.capture_done.store(true, Ordering::Relaxed);
            } else {
                let take = remaining.min(data.len());
                inner.buf.extend_from_slice(&data[..take]);
                if take < data.len() {
                    self.truncated.store(true, Ordering::Relaxed);
                    self.capture_done.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    /// 导出截至当前的发送字节数与正文预览。
    #[must_use]
    pub fn snapshot(&self) -> RequestTapSnapshot {
        let bytes_to_upstream = self.bytes_sent.load(Ordering::Relaxed);
        let binary_omitted = self.binary_omitted.load(Ordering::Relaxed);
        let truncated = self.truncated.load(Ordering::Relaxed);
        if binary_omitted {
            return RequestTapSnapshot {
                bytes_to_upstream,
                body: None,
                truncated: false,
                binary_omitted: true,
            };
        }
        let body = if let Ok(inner) = self.inner.lock() {
            if inner.cap.is_none() || inner.buf.is_empty() {
                None
            } else {
                let mut text = String::from_utf8_lossy(&inner.buf).into_owned();
                if truncated && let Some(cap) = inner.cap {
                    text.push_str(&format!("\n…[truncated at {cap} bytes]"));
                }
                Some(text)
            }
        } else {
            None
        };
        RequestTapSnapshot {
            bytes_to_upstream,
            body,
            truncated,
            binary_omitted,
        }
    }
}

/// Fast-Path 请求体零缓冲观测包装（保留内层 `Body::Error` 以传导 `BodyLimitError::TooLarge`）。
pub struct RequestTapBody<B> {
    inner: B,
    state: Arc<RequestTapState>,
}

impl<B> RequestTapBody<B> {
    pub fn new(inner: B, state: Arc<RequestTapState>) -> Self {
        Self { inner, state }
    }
}

impl<B> Body for RequestTapBody<B>
where
    B: Body<Data = Bytes> + Unpin,
{
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.state.absorb(data);
                }
                Poll::Ready(Some(Ok(frame)))
            }
            other => other,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// 溢写临时文件守卫（Drop 时自动删除，防止磁盘泄漏）。
#[derive(Debug)]
pub struct SpoolGuard {
    path: PathBuf,
}

impl SpoolGuard {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SpoolGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 启动期清理遗留的 `.spool` 临时文件（防止进程强杀后残留）。
pub fn cleanup_stale_spools(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("req-") && name.ends_with(".spool") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 收集结果（内存快速路径 或 溢写临时文件）。
pub enum InspectedBody {
    Memory {
        bytes: Bytes,
        scan: ScanResult,
        preview: Option<String>,
        preview_truncated: bool,
    },
    Spilled {
        guard: Arc<SpoolGuard>,
        total_len: u64,
        scan: ScanResult,
        preview: Option<String>,
        preview_truncated: bool,
    },
}

impl InspectedBody {
    /// 原始请求体总字节数。
    #[must_use]
    pub fn len(&self) -> u64 {
        match self {
            Self::Memory { bytes, .. } => bytes.len() as u64,
            Self::Spilled { total_len, .. } => *total_len,
        }
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 扫描提取到的原始顶层 `"model"`。
    #[must_use]
    pub fn original_model(&self) -> Option<&str> {
        match self {
            Self::Memory { scan, .. } | Self::Spilled { scan, .. } => scan.original_model(),
        }
    }

    /// 捕获的请求正文预览与是否截断。
    #[must_use]
    pub fn preview(&self) -> (Option<String>, bool) {
        match self {
            Self::Memory {
                preview,
                preview_truncated,
                ..
            }
            | Self::Spilled {
                preview,
                preview_truncated,
                ..
            } => (preview.clone(), *preview_truncated),
        }
    }

    /// 内存请求体的只读字节切片（若未溢写磁盘）。
    #[must_use]
    pub fn memory_bytes(&self) -> Option<&Bytes> {
        match self {
            Self::Memory { bytes, .. } => Some(bytes),
            Self::Spilled { .. } => None,
        }
    }

    /// 构造发往上游的流式 / 内存请求体，同时返回 `(body, out_len, model_rewritten)`。
    #[must_use]
    pub fn into_forward_body(self, rewrite_model: Option<&str>) -> (BoxBody, u64, bool) {
        match self {
            Self::Memory { bytes, scan, .. } => {
                if let Some(target_model) = rewrite_model
                    && let Some(rewritten) = rewrite_model_bytes(&bytes, &scan, target_model)
                {
                    let len = rewritten.len() as u64;
                    let body = crate::forward::full_body(rewritten);
                    return (body, len, true);
                }
                let len = bytes.len() as u64;
                let body = crate::forward::full_body(bytes);
                (body, len, false)
            }
            Self::Spilled {
                guard,
                total_len,
                scan,
                ..
            } => {
                let plan = rewrite_model.and_then(|model| scan.rewrite_plan(model));
                let modified = plan.is_some();
                let out_len = match &plan {
                    Some(p) => total_len - p.delete_len as u64 + p.insert_bytes.len() as u64,
                    None => total_len,
                };
                let body = stream_spilled_file(guard, total_len, out_len, plan);
                (body, out_len, modified)
            }
        }
    }
}

struct SpilledStreamBody {
    rx: tokio::sync::mpsc::Receiver<Result<Bytes, BoxError>>,
    remaining_hint: u64,
}

impl Body for SpilledStreamBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(Some(Ok(bytes))) => {
                self.remaining_hint = self.remaining_hint.saturating_sub(bytes.len() as u64);
                Poll::Ready(Some(Ok(Frame::data(bytes))))
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.remaining_hint)
    }
}

fn stream_spilled_file(
    guard: Arc<SpoolGuard>,
    total_len: u64,
    out_len: u64,
    plan: Option<ModelRewritePlan>,
) -> BoxBody {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, BoxError>>(4);
    tokio::spawn(async move {
        let _guard = guard;
        let mut file = match tokio::fs::File::open(_guard.path()).await {
            Ok(f) => f,
            Err(err) => {
                let _ = tx.send(Err(Box::new(err) as BoxError)).await;
                return;
            }
        };
        if let Some(plan) = plan {
            let prefix_len = plan.splice_offset as u64;
            if !send_file_range(&mut file, 0, prefix_len, &tx).await {
                return;
            }
            if !plan.insert_bytes.is_empty()
                && tx.send(Ok(Bytes::from(plan.insert_bytes))).await.is_err()
            {
                return;
            }
            let suffix_start = (plan.splice_offset + plan.delete_len) as u64;
            let suffix_len = total_len.saturating_sub(suffix_start);
            let _ = send_file_range(&mut file, suffix_start, suffix_len, &tx).await;
        } else {
            let _ = send_file_range(&mut file, 0, total_len, &tx).await;
        }
    });
    UnsyncBoxBody::new(SpilledStreamBody {
        rx,
        remaining_hint: out_len,
    })
}

async fn send_file_range(
    file: &mut tokio::fs::File,
    offset: u64,
    mut remaining: u64,
    tx: &tokio::sync::mpsc::Sender<Result<Bytes, BoxError>>,
) -> bool {
    if remaining == 0 {
        return true;
    }
    if let Err(err) = file.seek(std::io::SeekFrom::Start(offset)).await {
        let _ = tx.send(Err(Box::new(err) as BoxError)).await;
        return false;
    }
    let mut buf = vec![0u8; SPOOL_READ_CHUNK];
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        match file.read(&mut buf[..want]).await {
            Ok(0) => break,
            Ok(n) => {
                remaining -= n as u64;
                if tx
                    .send(Ok(Bytes::copy_from_slice(&buf[..n])))
                    .await
                    .is_err()
                {
                    return false;
                }
            }
            Err(err) => {
                let _ = tx.send(Err(Box::new(err) as BoxError)).await;
                return false;
            }
        }
    }
    true
}

/// 收集或溢写 JSON 请求体并同步做流式 `"model"` 扫描与正文捕获预览。
///
/// # Errors
/// 超过 `max_bytes` → [`ForwardError::TooLarge`]；空闲超时或读/溢写 I/O 失败 →
/// [`ForwardError::Protocol`]。
pub async fn collect_or_spill(
    body: Incoming,
    in_memory_limit: usize,
    max_bytes: u64,
    spool_dir: &Path,
    body_capture_cap: Option<usize>,
    idle_timeout: Duration,
) -> Result<InspectedBody, ForwardError> {
    let mut limited = LimitBody::new(body, max_bytes);
    let mut scanner = StreamingModelScanner::new();
    let mut mem_buf: Vec<u8> = Vec::new();
    let mut total_len: u64 = 0;

    // 溢写切换状态（超过 in_memory_limit 时创建 0600 临时文件）。
    let mut spool: Option<(tokio::fs::File, Arc<SpoolGuard>)> = None;
    let mut spill_preview_buf: Vec<u8> = Vec::new();
    let mut spill_preview_truncated = false;

    loop {
        let frame_res = tokio::time::timeout(idle_timeout, limited.frame())
            .await
            .map_err(|_| {
                ForwardError::Protocol("request body stalled beyond idle timeout".into())
            })?;
        let Some(frame) = frame_res else {
            break;
        };
        let frame = match frame {
            Ok(f) => f,
            Err(err) if is_body_limit_error(&err) => return Err(ForwardError::TooLarge),
            Err(err) => return Err(ForwardError::Protocol(Box::new(err))),
        };
        let Some(data) = frame.data_ref() else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        scanner.push(data);
        total_len = total_len.saturating_add(data.len() as u64);

        if let Some((file, _)) = &mut spool {
            file.write_all(data)
                .await
                .map_err(|err| ForwardError::Protocol(Box::new(err)))?;
            if let Some(cap) = body_capture_cap
                && !spill_preview_truncated
            {
                append_preview_bounded(
                    &mut spill_preview_buf,
                    data,
                    cap,
                    &mut spill_preview_truncated,
                );
            }
            continue;
        }

        if mem_buf.len().saturating_add(data.len()) > in_memory_limit {
            let (mut file, guard) = create_spool_file(spool_dir)
                .await
                .map_err(|err| ForwardError::Protocol(Box::new(err)))?;
            if !mem_buf.is_empty() {
                file.write_all(&mem_buf)
                    .await
                    .map_err(|err| ForwardError::Protocol(Box::new(err)))?;
            }
            file.write_all(data)
                .await
                .map_err(|err| ForwardError::Protocol(Box::new(err)))?;

            if let Some(cap) = body_capture_cap {
                append_preview_bounded(
                    &mut spill_preview_buf,
                    &mem_buf,
                    cap,
                    &mut spill_preview_truncated,
                );
                if !spill_preview_truncated {
                    append_preview_bounded(
                        &mut spill_preview_buf,
                        data,
                        cap,
                        &mut spill_preview_truncated,
                    );
                }
            }
            mem_buf = Vec::new();
            spool = Some((file, guard));
        } else {
            mem_buf.extend_from_slice(data);
        }
    }

    let scan = scanner.finish();
    if let Some((mut file, guard)) = spool {
        file.flush()
            .await
            .map_err(|err| ForwardError::Protocol(Box::new(err)))?;
        let preview = format_preview_from_slice(
            &spill_preview_buf,
            body_capture_cap,
            spill_preview_truncated,
        );
        return Ok(InspectedBody::Spilled {
            guard,
            total_len,
            scan,
            preview,
            preview_truncated: spill_preview_truncated,
        });
    }

    let bytes = Bytes::from(mem_buf);
    let (preview, preview_truncated) = build_memory_preview(&bytes, &scan, body_capture_cap);
    Ok(InspectedBody::Memory {
        bytes,
        scan,
        preview,
        preview_truncated,
    })
}

fn append_preview_bounded(buf: &mut Vec<u8>, data: &[u8], cap: usize, truncated: &mut bool) {
    let remaining = cap.saturating_sub(buf.len());
    if remaining == 0 {
        *truncated = true;
        return;
    }
    let take = remaining.min(data.len());
    buf.extend_from_slice(&data[..take]);
    if take < data.len() {
        *truncated = true;
    }
}

fn format_preview_from_slice(buf: &[u8], cap: Option<usize>, truncated: bool) -> Option<String> {
    let cap = cap?;
    if buf.is_empty() && !truncated {
        return None;
    }
    let mut text = String::from_utf8_lossy(buf).into_owned();
    if truncated {
        text.push_str(&format!("\n…[truncated at {cap} bytes]"));
    }
    if text.is_empty() { None } else { Some(text) }
}

fn build_memory_preview(
    bytes: &Bytes,
    scan: &ScanResult,
    body_capture_cap: Option<usize>,
) -> (Option<String>, bool) {
    let Some(cap) = body_capture_cap else {
        return (None, false);
    };
    if bytes.is_empty() {
        return (None, false);
    }
    // 当请求是含内联 base64 的合法 JSON 对象且内存可控（<= in_memory_inspect_bytes）时，
    // 为保证 daemon 能够完整剥离 base64 并保留其余文本，不在 64KiB 处腰斩 JSON；
    // 仅测试/极小上限（cap < 4096）严格按 cap 截断。
    if bytes.len() <= cap
        || (cap >= 4096 && scan.is_json_object && contains_inline_media_hint(bytes))
    {
        return (Some(String::from_utf8_lossy(bytes).into_owned()), false);
    }
    let mut text = String::from_utf8_lossy(&bytes[..cap]).into_owned();
    text.push_str(&format!("\n…[truncated at {cap} bytes]"));
    (Some(text), true)
}

fn contains_inline_media_hint(bytes: &[u8]) -> bool {
    (bytes.windows(7).any(|w| w == b";base64") && bytes.windows(5).any(|w| w == b"data:"))
        || (bytes.windows(8).any(|w| w == b"\"base64\"")
            && bytes.windows(6).any(|w| w == b"\"data\""))
        || bytes.windows(11).any(|w| w == b"\"file_data\"")
}

async fn create_spool_file(dir: &Path) -> std::io::Result<(tokio::fs::File, Arc<SpoolGuard>)> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::create_dir_all(&dir)?;
        if dir != std::env::temp_dir() {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = dir.join(format!("req-{}.spool", uuid::Uuid::new_v4()));
        let std_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let guard = Arc::new(SpoolGuard { path });
        Ok((tokio::fs::File::from_std(std_file), guard))
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_classification_handles_text_json_and_binary() {
        assert!(is_text_like_content_type(Some(
            "application/json; charset=utf-8"
        )));
        assert!(is_text_like_content_type(Some("text/event-stream")));
        assert!(is_text_like_content_type(Some("application/problem+json")));
        assert!(!is_text_like_content_type(Some(
            "multipart/form-data; boundary=abc"
        )));
        assert!(!is_text_like_content_type(Some("application/octet-stream")));
        assert!(!is_text_like_content_type(Some("image/png")));
        assert!(!is_text_like_content_type(Some("video/mp4")));
        assert!(!is_text_like_content_type(Some("application/pdf")));

        assert!(is_json_content_type(Some("application/json")));
        assert!(is_json_content_type(Some("application/vnd.api+json")));
        assert!(!is_json_content_type(Some(
            "multipart/form-data; boundary=abc"
        )));
        assert!(!is_json_content_type(Some("application/octet-stream")));
        assert!(is_json_content_type(None));
    }

    #[test]
    fn request_tap_state_omits_binary_and_truncates_text() {
        let bin_tap = RequestTapState::new(Some(1024), Some("multipart/form-data; boundary=x"));
        let sample = b"----x\r\nContent-Disposition: form-data\r\n";
        bin_tap.absorb(sample);
        let snap = bin_tap.snapshot();
        assert!(snap.binary_omitted);
        assert!(snap.body.is_none());
        assert_eq!(snap.bytes_to_upstream, sample.len() as u64);

        let sniff_tap = RequestTapState::new(Some(1024), None);
        sniff_tap.absorb(b"\x89PNG\r\n\x1a\n\x00\x00\x00");
        let snap = sniff_tap.snapshot();
        assert!(snap.binary_omitted);
        assert!(snap.body.is_none());

        let text_tap = RequestTapState::new(Some(5), Some("text/plain"));
        text_tap.absorb(b"hello world");
        let snap = text_tap.snapshot();
        assert!(!snap.binary_omitted);
        assert!(snap.truncated);
        assert_eq!(snap.bytes_to_upstream, 11);
        assert_eq!(snap.body.as_deref(), Some("hello\n…[truncated at 5 bytes]"));
    }

    #[tokio::test]
    async fn spilled_stream_rewrites_model_and_cleans_up_spool_file() {
        let tmp = std::env::temp_dir().join(format!(
            "qioqio-spool-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let raw = format!(
            r#"{{"messages":[{{"role":"user","content":"{}"}}],"model":"claude-3"}}"#,
            "z".repeat(4096)
        );
        let scan = crate::json_model::scan_bytes(raw.as_bytes());
        let (mut file, guard) = create_spool_file(&tmp).await.unwrap();
        let spool_path = guard.path().to_path_buf();
        file.write_all(raw.as_bytes()).await.unwrap();
        file.flush().await.unwrap();
        drop(file);

        let inspected = InspectedBody::Spilled {
            guard,
            total_len: raw.len() as u64,
            scan,
            preview: Some("preview".into()),
            preview_truncated: true,
        };
        let (mut body, out_len, modified) = inspected.into_forward_body(Some("mock-strong"));
        assert!(modified);
        let mut out = Vec::new();
        while let Some(Ok(frame)) = body.frame().await {
            if let Some(d) = frame.data_ref() {
                out.extend_from_slice(d);
            }
        }
        assert_eq!(out.len() as u64, out_len);
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["model"], "mock-strong");
        // Drop 后临时文件自动清理（等待 feeder task 收尾）。
        tokio::task::yield_now().await;
        for _ in 0..20 {
            if !spool_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!spool_path.exists(), "spool file must be removed on drop");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
