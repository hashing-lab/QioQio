//! 响应体 tap：字节透传（保序保时）+ 仅元数据采集（TTFT/字节数/usage）。
//!
//! 关键约束（阶段任务 1）：
//! - 逐块读取、逐块写出并立即交给下层（hyper 负责写出即 flush）——绝不
//!   缓冲完整响应；usage 解析在透传的同一轮 poll 内完成，**不改变内容
//!   顺序或时序**；
//! - 扫描缓冲有硬上限（SSE 单事件 [`crate::sse::DEFAULT_MAX_EVENT_BYTES`]、
//!   JSON 累计 [`MAX_JSON_SCAN_BYTES`]）：超限只停用扫描（usage 缺席），
//!   正文转发不受任何影响；
//! - 客户端取消 → 本 body 被 hyper drop → upstream body 随之 drop →
//!   hyper client 连接关闭（取消传导到上游），FlowOutcome=client_cancelled。

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bytes::Bytes;
use http_body::Body;
use http_body_util::BodyExt as _;

use qioqio_contract::{GatewayHookEvent, UsageQuality};

use crate::flow::{FlowOutcome, FlowRecord, FlowSink};
use crate::hooks::HookBus;
use crate::llm::protocol::{AdapterKind, UsageAccumulator};
use crate::sse::{DEFAULT_MAX_EVENT_BYTES, SseDecodeError, SseDecoder};
use crate::upload::{
    RequestTapState, is_text_like_content_type, looks_like_binary, normalized_mime,
};

/// 非流式 JSON 响应的 usage 扫描累计上限（正文照常透传）。
pub const MAX_JSON_SCAN_BYTES: usize = 16 * 1024 * 1024;

/// tap 配置（预填的元数据 + 出口）。
pub struct TapConfig {
    pub sink: Arc<dyn FlowSink>,
    /// 预填字段（decision/provider/model/连接元数据等；时序与 outcome 由
    /// tap 补齐）。
    pub base: FlowRecord,
    pub adapter: Option<AdapterKind>,
    /// 响应正文捕获上限（`Some(cap)` = storeBodies 开启；None = 关闭）。
    pub body_capture: Option<usize>,
    /// 流式透传路径（Fast-Path）的请求体观测状态（由 tap 终结时回收）。
    pub request_tap: Option<Arc<RequestTapState>>,
    /// Stage 06：生命周期 Hook 总线（非阻塞采集 UpstreamChunk / 完成 / 取消事件）。
    pub hooks: Option<Arc<HookBus>>,
}

/// 按响应 content-type 选择扫描器（SSE / JSON / 关闭）。
#[derive(Debug)]
pub(crate) enum Scanner {
    Sse {
        decoder: SseDecoder,
        adapter: AdapterKind,
        acc: UsageAccumulator,
        first_event_at: Option<Instant>,
    },
    Json {
        adapter: AdapterKind,
        buf: Vec<u8>,
        overflow: bool,
    },
    Disabled,
}

impl Scanner {
    fn select(content_type: Option<&str>, adapter: Option<AdapterKind>) -> Self {
        let Some(adapter) = adapter else {
            return Self::Disabled;
        };
        let ct = content_type.unwrap_or("").to_ascii_lowercase();
        if ct.contains("text/event-stream") {
            Self::Sse {
                decoder: SseDecoder::new(DEFAULT_MAX_EVENT_BYTES),
                adapter,
                acc: UsageAccumulator::new(),
                first_event_at: None,
            }
        } else if ct.contains("json") || ct.is_empty() {
            Self::Json {
                adapter,
                buf: Vec::new(),
                overflow: false,
            }
        } else {
            Self::Disabled
        }
    }

    /// 喂入透传字节；返回 true = 刚解析出首个 SSE 事件（first_event 时点）。
    fn absorb(&mut self, data: &[u8], now: Instant) -> bool {
        let mut first_event = false;
        match self {
            Self::Sse {
                decoder,
                adapter,
                acc,
                first_event_at,
            } => match decoder.push(data) {
                Ok(events) => {
                    for event in events {
                        if first_event_at.is_none() {
                            *first_event_at = Some(now);
                            first_event = true;
                        }
                        adapter.absorb_sse_event(&event, acc);
                    }
                }
                Err(SseDecodeError::Overflow) => {
                    // 有界缓冲超限：停用扫描，正文不受影响（usage 缺席如实）。
                    *self = Self::Disabled;
                }
            },
            Self::Json { buf, overflow, .. } => {
                if *overflow {
                    return false;
                }
                if buf.len() + data.len() > MAX_JSON_SCAN_BYTES {
                    *overflow = true;
                    buf.clear();
                    return false;
                }
                buf.extend_from_slice(data);
            }
            Self::Disabled => {}
        }
        first_event
    }

    /// 流结束：产出 usage（解析失败 → None，不编造）。
    fn finish(self) -> Option<qioqio_contract::Usage> {
        match self {
            Self::Sse { acc, .. } => acc.finish(UsageQuality::Upstream),
            Self::Json {
                adapter,
                buf,
                overflow,
            } => {
                if overflow {
                    return None;
                }
                let value: serde_json::Value = serde_json::from_slice(&buf).ok()?;
                adapter.parse_usage_json(&value)
            }
            Self::Disabled => None,
        }
    }
}

struct TapMutable {
    sink: Option<Arc<dyn FlowSink>>,
    base: FlowRecord,
    started: Instant,
    status: u16,
    ttft: Option<Instant>,
    first_event: Option<Instant>,
    bytes: u64,
    scanner: Scanner,
    /// 正文捕获（storeBodies）：Some((buf, truncated, cap))；None = 关闭。
    /// 有界：到 cap 后停止累计，只置截断标记，转发不受影响。
    capture: Option<(Vec<u8>, bool, usize)>,
    sniff_binary: bool,
    request_tap: Option<Arc<RequestTapState>>,
    hooks: Option<Arc<HookBus>>,
    chunk_index: u64,
    finished: bool,
}

impl TapMutable {
    /// 终结并落一条 FlowRecord（幂等）。
    fn finish(&mut self, outcome: FlowOutcome, error_detail: Option<String>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let duration = self.started.elapsed();
        // usage：SSE 取已完结事件的累计；JSON 未完整（取消/超限）→ None
        // （绝不编造）。
        let usage = self.take_scanner_usage();
        let mut record = std::mem::take(&mut self.base);
        record.status = self.status;
        record.ttft_ms = self
            .ttft
            .map(|at| at.duration_since(self.started).as_millis() as u64);
        record.first_event_ms = self
            .first_event
            .map(|at| at.duration_since(self.started).as_millis() as u64);
        record.duration_ms = duration.as_millis() as u64;
        record.bytes_to_client = self.bytes;
        record.usage = usage;
        record.outcome = outcome;
        if let Some(detail) = error_detail {
            // 仅元数据/错误形状；上游错误 detail 由 ForwardError 生成，
            // 不含请求或响应正文。
            record.detail = if record.detail.is_empty() {
                detail
            } else {
                format!("{}; {detail}", record.detail)
            };
        }
        if let Some(rtap) = self.request_tap.take() {
            let snap = rtap.snapshot();
            record.bytes_to_upstream = snap.bytes_to_upstream;
            if let Some(body) = snap.body {
                record.request_body = Some(body);
            }
            record.request_body_truncated = snap.truncated;
            record.request_binary_omitted = snap.binary_omitted;
        }
        if let Some((buf, truncated, cap)) = &self.capture {
            let mut text = String::from_utf8_lossy(buf).into_owned();
            if *truncated {
                text.push_str(&format!("\n…[truncated at {cap} bytes]"));
                record.response_body_truncated = true;
            }
            if !text.is_empty() {
                record.response_body = Some(text);
            }
        }
        if let Some(hooks) = self.hooks.take() {
            let ev = match outcome {
                FlowOutcome::Completed => GatewayHookEvent::ResponseCompleted,
                FlowOutcome::ClientCancelled => GatewayHookEvent::RequestCancelled,
                FlowOutcome::UpstreamError | FlowOutcome::Rejected => {
                    GatewayHookEvent::RequestFailed
                }
            };
            hooks.emit_nonblocking(
                ev,
                &record.connection_id,
                serde_json::json!({
                    "status": record.status,
                    "bytesToClient": record.bytes_to_client,
                    "durationMs": record.duration_ms,
                }),
            );
        }
        if let Some(sink) = self.sink.take() {
            sink.record(record);
        }
    }

    fn take_scanner_usage(&mut self) -> Option<qioqio_contract::Usage> {
        let scanner = std::mem::replace(&mut self.scanner, Scanner::Disabled);
        scanner.finish()
    }
}

/// 透传 + 采集的响应 body。
pub struct TapBody<B> {
    inner: B,
    state: Arc<Mutex<TapMutable>>,
}

impl<B> Drop for TapBody<B> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            // 未走到终态 = 客户端取消（hyper drop body）→ 记录并级联取消
            // upstream（inner drop 由 hyper client 处理连接关闭）。
            state.finish(FlowOutcome::ClientCancelled, None);
        }
    }
}

impl<B> Body for TapBody<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    type Data = Bytes;
    type Error = crate::forward::BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let inner = Pin::new(&mut this.inner);
        match inner.poll_frame(cx) {
            std::task::Poll::Pending => std::task::Poll::Pending,
            std::task::Poll::Ready(None) => {
                if let Ok(mut state) = this.state.lock() {
                    state.finish(FlowOutcome::Completed, None);
                }
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Ready(Some(Err(err))) => {
                let boxed: crate::forward::BoxError = err.into();
                if let Ok(mut state) = this.state.lock() {
                    state.finish(
                        FlowOutcome::UpstreamError,
                        Some(format!("upstream body error: {boxed}")),
                    );
                }
                std::task::Poll::Ready(Some(Err(boxed)))
            }
            std::task::Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref()
                    && let Ok(mut state) = this.state.lock()
                {
                    if state.ttft.is_none() {
                        state.ttft = Some(Instant::now());
                    }
                    let now = state.ttft.expect("just set");
                    state.bytes = state.bytes.saturating_add(data.len() as u64);
                    state.chunk_index = state.chunk_index.saturating_add(1);
                    if let Some(hooks) = state.hooks.as_ref() {
                        hooks.emit_nonblocking(
                            GatewayHookEvent::UpstreamChunk,
                            &state.base.connection_id,
                            serde_json::json!({
                                "chunkIndex": state.chunk_index,
                                "chunkBytes": data.len(),
                                "elapsedMs": now.duration_since(state.started).as_millis() as u64,
                            }),
                        );
                    }
                    let first_event = state.scanner.absorb(data, now);
                    if first_event {
                        state.first_event = Some(now);
                    }
                    // 正文捕获：按 Content-Type / 魔数过滤二进制后有界累计（透传不受影响）。
                    if state.sniff_binary {
                        if state
                            .capture
                            .as_ref()
                            .is_some_and(|(buf, _, _)| buf.is_empty())
                            && looks_like_binary(data)
                        {
                            state.capture = None;
                            state.base.response_binary_omitted = true;
                        }
                        state.sniff_binary = false;
                    }
                    if let Some((buf, truncated, cap)) = &mut state.capture
                        && !*truncated
                    {
                        let remaining = cap.saturating_sub(buf.len());
                        if remaining == 0 {
                            *truncated = true;
                        } else {
                            let take = remaining.min(data.len());
                            buf.extend_from_slice(&data[..take]);
                            if take < data.len() {
                                *truncated = true;
                            }
                        }
                    }
                }
                // 原帧原样透传（顺序与时序不变）。
                std::task::Poll::Ready(Some(Ok(frame)))
            }
        }
    }
}

/// 包装上游响应 body（按 content-type 选择扫描器）。
#[must_use]
pub fn tap_response(
    body: crate::forward::BoxBody,
    config: TapConfig,
    started: Instant,
    status: u16,
    content_type: Option<&str>,
    streaming_hint: bool,
) -> crate::forward::BoxBody {
    let streaming = content_type
        .map(|ct| ct.to_ascii_lowercase().contains("text/event-stream"))
        .unwrap_or(false)
        || streaming_hint;
    let scanner = Scanner::select(content_type, config.adapter);
    let mut base = config.base;
    base.streaming = streaming;
    base.response_content_type = normalized_mime(content_type);
    let is_text = is_text_like_content_type(content_type);
    let capture = if config.body_capture.is_some() && !is_text {
        base.response_binary_omitted = true;
        None
    } else {
        config
            .body_capture
            .map(|cap| (Vec::with_capacity(cap.min(8 * 1024)), false, cap))
    };
    let sniff_binary = content_type.is_none() && capture.is_some();
    let state = Arc::new(Mutex::new(TapMutable {
        sink: Some(config.sink),
        base,
        started,
        status,
        ttft: None,
        first_event: None,
        bytes: 0,
        scanner,
        capture,
        sniff_binary,
        request_tap: config.request_tap,
        hooks: config.hooks,
        chunk_index: 0,
        finished: false,
    }));
    TapBody { inner: body, state }.boxed_unsync()
}

/// 供测试/上层直接驱动 scanner 语义的薄封装（与 [`tap_response`] 同逻辑）。
#[cfg(test)]
pub(crate) fn scanner_for_test(
    content_type: Option<&str>,
    adapter: Option<AdapterKind>,
) -> Scanner {
    Scanner::select(content_type, adapter)
}

/// SSE 事件暴露（单元测试用）。
#[cfg(test)]
use crate::sse::SseEvent as TopLevelSseEvent;

#[cfg(test)]
pub(crate) fn feed_event_for_test(scanner: &mut Scanner, event: &TopLevelSseEvent) {
    if let Scanner::Sse {
        decoder,
        adapter,
        acc,
        first_event_at,
    } = scanner
    {
        // 复用 push：把序列化事件喂回去。
        let mut wire = event.data.clone().into_bytes();
        wire.extend_from_slice(b"\n\n");
        let _ = decoder.push(&wire);
        if first_event_at.is_none() {
            *first_event_at = Some(Instant::now());
        }
        adapter.absorb_sse_event(event, acc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::{FlowOutcome, FlowRecorder};
    use crate::sse::SseEvent;
    use std::sync::Arc;
    use std::time::Duration;

    fn json_flow_record() -> FlowRecord {
        FlowRecord {
            connection_id: "conn-tap".to_string(),
            endpoint_id: "ep-1".to_string(),
            adapter: "anthropic_messages".to_string(),
            decision: "keep".to_string(),
            method: "POST".to_string(),
            host: "origin".to_string(),
            port: 443,
            path: "/v1/messages".to_string(),
            status: 200,
            ..FlowRecord::default()
        }
    }

    /// channel 驱动的 body（背压测试用同款）。
    struct ChanBody(tokio::sync::mpsc::Receiver<Bytes>);

    impl Body for ChanBody {
        type Data = Bytes;
        type Error = std::convert::Infallible;
        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
            Pin::new(&mut self.0)
                .poll_recv(cx)
                .map(|item| item.map(|bytes| Ok(http_body::Frame::data(bytes))))
        }
    }

    #[tokio::test]
    async fn sse_passthrough_is_byte_identical_and_usage_recorded() {
        let recorder = Arc::new(FlowRecorder::new());
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(4);
        let expected = concat!(
            "event: message_start\r\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":25,\"cache_read_input_tokens\":4}}}\r\n\r\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"he\"}}\r\n\r\n",
            "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":17}}\r\n\r\n",
            "data: [DONE]\r\n\r\n",
        );
        // 分片喂入（跨事件边界切割），验证透传字节与顺序。
        let pieces: Vec<&str> = expected.split_inclusive("\r\n\r\n").collect();
        let sent = tokio::spawn(async move {
            for piece in pieces {
                tx.send(Bytes::from(piece)).await.unwrap();
            }
        });
        let body: crate::forward::BoxBody = ChanBody(rx)
            .map_err(|err: std::convert::Infallible| -> crate::forward::BoxError { match err {} })
            .boxed_unsync();
        let mut tapped = tap_response(
            body,
            TapConfig {
                sink: Arc::clone(&recorder) as Arc<dyn FlowSink>,
                base: json_flow_record(),
                adapter: Some(AdapterKind::AnthropicMessages),
                body_capture: None,
                request_tap: None,
                hooks: None,
            },
            Instant::now(),
            200,
            Some("text/event-stream"),
            false,
        );
        let mut got = Vec::new();
        while let Some(Ok(frame)) = http_body_util::BodyExt::frame(&mut tapped).await {
            got.extend_from_slice(frame.data_ref().unwrap());
        }
        assert_eq!(
            String::from_utf8(got).unwrap(),
            expected,
            "透传必须逐字节一致"
        );
        sent.await.unwrap();

        let records = recorder.snapshot();
        assert_eq!(records.len(), 1, "唯一终态记录: {:?}", records);
        let record = &records[0];
        assert_eq!(record.outcome, FlowOutcome::Completed);
        assert!(record.streaming);
        assert_eq!(record.bytes_to_client, expected.len() as u64);
        let usage = record.usage.clone().expect("usage parsed");
        assert_eq!(
            (usage.tokens_in, usage.tokens_out, usage.cached),
            (25, 17, 4)
        );
        assert_eq!(usage.quality, UsageQuality::Upstream);
    }

    #[tokio::test]
    async fn client_cancel_records_client_cancelled_once() {
        let recorder = Arc::new(FlowRecorder::new());
        let (_tx, rx) = tokio::sync::mpsc::channel::<Bytes>(1);
        let body: crate::forward::BoxBody = ChanBody(rx)
            .map_err(|err: std::convert::Infallible| -> crate::forward::BoxError { match err {} })
            .boxed_unsync();
        let tapped = tap_response(
            body,
            TapConfig {
                sink: Arc::clone(&recorder) as Arc<dyn FlowSink>,
                base: json_flow_record(),
                adapter: Some(AdapterKind::AnthropicMessages),
                body_capture: None,
                request_tap: None,
                hooks: None,
            },
            Instant::now(),
            200,
            Some("text/event-stream"),
            false,
        );
        drop(tapped);
        let records = recorder.snapshot();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, FlowOutcome::ClientCancelled);
    }

    #[tokio::test]
    async fn json_response_usage_parsed_on_completion() {
        let recorder = Arc::new(FlowRecorder::new());
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(2);
        tokio::spawn(async move {
            let payload = serde_json::json!({"usage": {"input_tokens": 5, "output_tokens": 2}});
            tx.send(Bytes::from(payload.to_string())).await.unwrap();
        });
        let body: crate::forward::BoxBody = ChanBody(rx)
            .map_err(|err: std::convert::Infallible| -> crate::forward::BoxError { match err {} })
            .boxed_unsync();
        let mut tapped = tap_response(
            body,
            TapConfig {
                sink: Arc::clone(&recorder) as Arc<dyn FlowSink>,
                base: json_flow_record(),
                adapter: Some(AdapterKind::OpenAiChat),
                body_capture: None,
                request_tap: None,
                hooks: None,
            },
            Instant::now(),
            200,
            Some("application/json"),
            false,
        );
        while http_body_util::BodyExt::frame(&mut tapped).await.is_some() {}
        let record = &recorder.snapshot()[0];
        let usage = record.usage.clone().expect("json usage parsed");
        assert_eq!((usage.tokens_in, usage.tokens_out), (5, 2));
    }

    #[tokio::test]
    async fn scanner_overflow_disables_usage_but_keeps_flow() {
        let recorder = Arc::new(FlowRecorder::new());
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(2);
        tokio::spawn(async move {
            // 单事件超过解码缓冲上限（测试用小上限不可行——这里直接喂
            // 超过 1MiB 的一整块未完结事件）。
            let big = vec![b'a'; DEFAULT_MAX_EVENT_BYTES + 16];
            let mut payload = b"data: ".to_vec();
            payload.extend_from_slice(&big);
            tx.send(Bytes::from(payload)).await.unwrap();
        });
        let body: crate::forward::BoxBody = ChanBody(rx)
            .map_err(|err: std::convert::Infallible| -> crate::forward::BoxError { match err {} })
            .boxed_unsync();
        let mut tapped = tap_response(
            body,
            TapConfig {
                sink: Arc::clone(&recorder) as Arc<dyn FlowSink>,
                base: json_flow_record(),
                adapter: Some(AdapterKind::AnthropicMessages),
                body_capture: None,
                request_tap: None,
                hooks: None,
            },
            Instant::now(),
            200,
            Some("text/event-stream"),
            false,
        );
        let mut got = 0usize;
        while let Some(Ok(frame)) = http_body_util::BodyExt::frame(&mut tapped).await {
            got += frame.data_ref().unwrap().len();
        }
        assert!(got > DEFAULT_MAX_EVENT_BYTES, "正文必须完整透传");
        let record = &recorder.snapshot()[0];
        assert_eq!(record.outcome, FlowOutcome::Completed);
        assert!(record.usage.is_none(), "超限后 usage 缺席（不编造）");
        assert_eq!(record.bytes_to_client as usize, got);
    }

    #[tokio::test]
    async fn ttft_is_first_body_byte_delay() {
        let recorder = Arc::new(FlowRecorder::new());
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(1);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            tx.send(Bytes::from_static(b"data: x\n\n")).await.unwrap();
        });
        let body: crate::forward::BoxBody = ChanBody(rx)
            .map_err(|err: std::convert::Infallible| -> crate::forward::BoxError { match err {} })
            .boxed_unsync();
        let mut tapped = tap_response(
            body,
            TapConfig {
                sink: Arc::clone(&recorder) as Arc<dyn FlowSink>,
                base: json_flow_record(),
                adapter: Some(AdapterKind::AnthropicMessages),
                body_capture: None,
                request_tap: None,
                hooks: None,
            },
            Instant::now(),
            200,
            Some("text/event-stream"),
            false,
        );
        while http_body_util::BodyExt::frame(&mut tapped).await.is_some() {}
        let record = &recorder.snapshot()[0];
        let ttft = record.ttft_ms.expect("ttft recorded");
        assert!(ttft >= 120, "ttft should reflect upstream delay: {ttft}ms");
        assert!(record.first_event_ms.is_some());
    }

    #[test]
    fn scanner_selection_by_content_type() {
        let mut scanner =
            scanner_for_test(Some("text/event-stream"), Some(AdapterKind::OpenAiChat));
        let event = SseEvent {
            event: None,
            data: serde_json::json!({"usage": {"prompt_tokens": 3, "completion_tokens": 1}})
                .to_string(),
            id: None,
        };
        feed_event_for_test(&mut scanner, &event);
        let usage = scanner.finish().expect("usage");
        assert_eq!((usage.tokens_in, usage.tokens_out), (3, 1));

        // 无 adapter / 二进制内容 → 不扫描。
        let mut scanner = scanner_for_test(
            Some("application/octet-stream"),
            Some(AdapterKind::OpenAiChat),
        );
        scanner.absorb(b"\x00\x01binary", Instant::now());
        assert!(scanner.finish().is_none());
    }
}
