//! 事件总线：gateway `EventSink` 桥接 + SSE ring/replay + events.jsonl 落盘。
//!
//! - `RuntimeEvent`（契约 §1.12）只允许元数据；`type` 是开放集合（gateway
//!   的事件词原样保留，如 `connection.open` / `decision`）；
//! - ring 有界（SSE `Last-Event-ID` 续传只回放 ring 内事件；daemon 重启后
//!   seq 归零，客户端不能依赖跨重启连续——plan §5.7）；
//! - JSONL 落盘前经过 scrub（元数据本已无密钥，防御性二次脱敏）。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use qioqio_contract::{
    AttributionConfidence, EventEvidence, RuntimeEvent, RuntimeEventObservation, RuntimeEventScope,
    RuntimeEventSource,
};
use serde_json::Value;
use tokio::sync::broadcast;

use crate::logging::Logger;

/// ring 容量（回放窗口）。
pub const EVENT_RING_CAPACITY: usize = 4096;

/// 带序号的已发布事件。
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    /// 单调序号（`evt-<n>`）。
    pub seq: u64,
    /// canonical 事件。
    pub event: RuntimeEvent,
}

#[derive(Debug)]
struct BusState {
    seq: u64,
    ring: VecDeque<StoredEvent>,
}

/// 事件总线（ring + broadcast）。
pub struct EventBus {
    capacity: usize,
    state: Mutex<BusState>,
    tx: broadcast::Sender<StoredEvent>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(EVENT_RING_CAPACITY)
    }
}

impl EventBus {
    /// 构造（broadcast 缓冲 256；慢消费者丢失走 Lagged 如实处理）。
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(256);
        Self {
            capacity,
            state: Mutex::new(BusState {
                seq: 0,
                ring: VecDeque::with_capacity(capacity),
            }),
            tx,
        }
    }

    /// 发布事件（ring + broadcast）；返回带序号的副本。
    pub fn publish(
        &self,
        type_: &str,
        source: RuntimeEventSource,
        scope: RuntimeEventScope,
        payload: Value,
    ) -> StoredEvent {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.seq += 1;
        let stored = StoredEvent {
            seq: guard.seq,
            event: RuntimeEvent {
                id: format!("evt-{}", guard.seq),
                at: now_unix_ms(),
                r#type: type_.to_string(),
                source,
                launch_session_id: None,
                request_id: None,
                agent_id: None,
                evidence: None,
                observation: RuntimeEventObservation::Observed,
                confidence: Some(AttributionConfidence::Unknown),
                scope,
                payload: Some(payload),
            },
        };
        if guard.ring.len() >= self.capacity {
            guard.ring.pop_front();
        }
        guard.ring.push_back(stored.clone());
        // 订阅者不存在时 send 返回 Err——属正常，忽略。
        let _ = self.tx.send(stored.clone());
        stored
    }

    /// 订阅实时流（接收订阅之后的事件）。
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<StoredEvent> {
        self.tx.subscribe()
    }

    /// 回放 `seq > last_seq` 的事件（ring 窗口内）。
    #[must_use]
    pub fn replay_after(&self, last_seq: u64) -> Vec<StoredEvent> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ring
            .iter()
            .filter(|stored| stored.seq > last_seq)
            .cloned()
            .collect()
    }

    /// 当前最大 seq（客户端无 Last-Event-ID 时不回放历史）。
    #[must_use]
    pub fn current_seq(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .seq
    }

    /// ring 快照（诊断用）。
    #[must_use]
    pub fn snapshot(&self) -> Vec<StoredEvent> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ring
            .iter()
            .cloned()
            .collect()
    }
}

/// gateway `EventSink` 桥：事件词 → `RuntimeEvent`（source 按 `role` 字段
/// 映射）+ ring/broadcast + events.jsonl（0600 追加，仅元数据）。
pub struct BridgeSink {
    bus: std::sync::Arc<EventBus>,
    logger: std::sync::Arc<Logger>,
    jsonl_path: std::path::PathBuf,
    jsonl: Mutex<Option<std::fs::File>>,
}

impl std::fmt::Debug for BridgeSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BridgeSink")
            .field("jsonl_path", &self.jsonl_path)
            .finish_non_exhaustive()
    }
}

impl BridgeSink {
    /// 构造（打开 JSONL 追加句柄；失败只降级为内存 bus，不影响服务）。
    #[must_use]
    pub fn new(
        bus: std::sync::Arc<EventBus>,
        logger: std::sync::Arc<Logger>,
        jsonl_path: std::path::PathBuf,
    ) -> Self {
        use std::os::unix::fs::OpenOptionsExt;
        let jsonl = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&jsonl_path)
            .ok();
        Self {
            bus,
            logger,
            jsonl_path,
            jsonl: Mutex::new(jsonl),
        }
    }

    /// JSONL 路径。
    #[must_use]
    pub fn jsonl_path(&self) -> &std::path::Path {
        &self.jsonl_path
    }

    /// 事件总线句柄（FlowBridge 等需要直接发布事件的组件用）。
    #[must_use]
    pub fn bus(&self) -> Arc<EventBus> {
        Arc::clone(&self.bus)
    }
}

impl qioqio_gateway::events::EventSink for BridgeSink {
    fn emit(&self, event: &str, fields: Value) {
        let source = fields
            .get("role")
            .and_then(Value::as_str)
            .map(source_from_role)
            .unwrap_or(RuntimeEventSource::Control);
        let scope = scope_for(event);
        let stored = self.bus.publish(event, source, scope, fields.clone());
        self.logger.debug(
            "event",
            serde_json::json!({"id": stored.event.id, "type": event}),
        );
        let mut line = fields;
        crate::logging::scrub_value(&mut line);
        let record = serde_json::json!({
            "id": stored.event.id,
            "at": stored.event.at,
            "type": event,
            "source": stored.event.source,
            "scope": stored.event.scope,
            "fields": line,
        });
        if let Ok(mut guard) = self.jsonl.lock()
            && let Some(file) = guard.as_mut()
        {
            use std::io::Write;
            let _ = writeln!(file, "{record}");
        }
    }
}

fn source_from_role(role: &str) -> RuntimeEventSource {
    match role {
        "frontend" => RuntimeEventSource::Frontend,
        "mitm" | "gateway" => RuntimeEventSource::Mitm,
        "watchdog" => RuntimeEventSource::Watchdog,
        _ => RuntimeEventSource::Control,
    }
}

fn scope_for(event: &str) -> RuntimeEventScope {
    match event {
        "connection.open"
        | "connection.closed"
        | "proxy_loop_blocked"
        | "internal_connect_rejected"
        | "mitm_tls_failed" => RuntimeEventScope::Connection,
        "decision" | "upstream_error" | "websocket_not_supported" | "session_auth_rejected" => {
            RuntimeEventScope::Request
        }
        "ready" | "shutdown" => RuntimeEventScope::System,
        _ => RuntimeEventScope::Session,
    }
}

/// unix ms（事件时间戳）。
#[must_use]
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 证据引用便捷构造。
#[must_use]
pub fn evidence(kind: &str, reference: &str) -> EventEvidence {
    EventEvidence {
        kind: kind.to_string(),
        r#ref: reference.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::Logger;
    use qioqio_core::LogLevel;
    use qioqio_gateway::events::EventSink as _;

    #[test]
    fn publish_replay_and_ring_bounds() {
        let bus = EventBus::new(4);
        for i in 0..6 {
            bus.publish(
                "connection.open",
                RuntimeEventSource::Frontend,
                RuntimeEventScope::Connection,
                serde_json::json!({"n": i}),
            );
        }
        let snapshot = bus.snapshot();
        assert_eq!(snapshot.len(), 4, "ring bounded");
        assert_eq!(snapshot[0].event.payload.clone().unwrap()["n"], 2);
        assert_eq!(snapshot[3].event.id, "evt-6");
        let replay = bus.replay_after(3);
        assert_eq!(replay.len(), 3);
        assert_eq!(replay[0].seq, 4);
    }

    #[test]
    fn bridge_sink_maps_role_to_source_and_scopes() {
        let temp = std::env::temp_dir().join(format!(
            "qioqio-daemon-events-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&temp).unwrap();
        let bus = std::sync::Arc::new(EventBus::default());
        let logger = std::sync::Arc::new(Logger::new(LogLevel::Error, ""));
        let sink = BridgeSink::new(
            std::sync::Arc::clone(&bus),
            logger,
            temp.join("events.jsonl"),
        );
        sink.emit(
            "decision",
            serde_json::json!({"role": "mitm", "decision": "keep"}),
        );
        sink.emit(
            "ready",
            serde_json::json!({"role": "frontend", "listen": "127.0.0.1:0"}),
        );
        let snapshot = bus.snapshot();
        assert_eq!(snapshot[0].event.source, RuntimeEventSource::Mitm);
        assert_eq!(snapshot[0].event.scope, RuntimeEventScope::Request);
        assert_eq!(snapshot[1].event.source, RuntimeEventSource::Frontend);
        assert_eq!(snapshot[1].event.scope, RuntimeEventScope::System);
        // JSONL 已落盘且无敏感键。
        let text = std::fs::read_to_string(temp.join("events.jsonl")).unwrap();
        assert!(text.contains("\"decision\""));
        assert!(!text.to_ascii_lowercase().contains("authorization"));
        std::fs::remove_dir_all(&temp).unwrap();
    }
}
