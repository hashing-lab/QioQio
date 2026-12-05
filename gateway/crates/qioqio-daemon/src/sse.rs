//! SSE 帧构造与流式 body（契约 §3.12 / plan §5.7）。
//!
//! - 帧格式：`event: runtime\ nid: evt-<n>\ndata: <RuntimeEvent JSON>\n\n`；
//! - 心跳：`: ping` 注释帧，默认 15s（daemon 可注入更短窗口供测试）；
//! - `Last-Event-ID` 续传：ring 窗口内回放（重启后 seq 归零，客户端不能
//!   依赖跨重启连续）；
//! - data 载荷只含元数据；写出前统一插入 `contractVersion`。

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http_body::Frame;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::events::StoredEvent;

/// SSE 流式 body（mpsc 驱动；连接关闭时 sender drop → body 结束）。
pub struct SseBody {
    rx: mpsc::Receiver<Bytes>,
}

impl SseBody {
    /// 由 channel 接收端构造。
    #[must_use]
    pub fn new(rx: mpsc::Receiver<Bytes>) -> Self {
        Self { rx }
    }
}

impl http_body::Body for SseBody {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        match Pin::new(&mut self.rx).poll_recv(cx) {
            Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(Frame::data(bytes)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// 单帧编码。
#[must_use]
pub fn frame(stored: &StoredEvent) -> Bytes {
    let mut data = serde_json::to_value(&stored.event).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut data {
        map.insert(
            "contractVersion".to_string(),
            Value::from(qioqio_contract::CONTRACT_VERSION),
        );
    }
    Bytes::from(format!(
        "event: runtime\nid: {}\ndata: {data}\n\n",
        stored.event.id
    ))
}

/// 心跳注释帧。
#[must_use]
pub fn heartbeat() -> Bytes {
    Bytes::from(": ping\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventBus;
    use qioqio_contract::{RuntimeEventScope, RuntimeEventSource};

    #[test]
    fn frame_contains_event_id_and_contract_version() {
        let bus = EventBus::default();
        let stored = bus.publish(
            "connection.open",
            RuntimeEventSource::Frontend,
            RuntimeEventScope::Connection,
            serde_json::json!({"connection_id": "conn-1"}),
        );
        let text = String::from_utf8(frame(&stored).to_vec()).unwrap();
        assert!(text.starts_with("event: runtime\n"));
        assert!(text.contains(&format!("id: {}", stored.event.id)));
        assert!(text.contains("\"contractVersion\":1"));
        assert!(text.contains("connection.open"));
        assert!(text.ends_with("\n\n"));
    }

    #[test]
    fn heartbeat_is_comment_frame() {
        assert_eq!(heartbeat().as_ref(), b": ping\n\n");
    }

    #[test]
    fn body_polls_channel_frames() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let (tx, rx) = mpsc::channel(2);
            tx.send(Bytes::from_static(b"hello")).await.unwrap();
            drop(tx);
            let mut body = std::pin::pin!(SseBody::new(rx));
            let waker = std::task::Waker::noop();
            let mut cx = Context::from_waker(waker);
            match http_body::Body::poll_frame(body.as_mut(), &mut cx) {
                Poll::Ready(Some(Ok(frame))) => {
                    let bytes = frame.into_data().unwrap();
                    assert_eq!(&bytes[..], b"hello");
                }
                other => panic!("expected frame, got {other:?}"),
            }
            assert!(matches!(
                http_body::Body::poll_frame(body.as_mut(), &mut cx),
                Poll::Ready(None)
            ));
        });
    }
}
