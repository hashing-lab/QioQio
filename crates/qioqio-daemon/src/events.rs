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
    RuntimeEventSource, TlsPinningHostEvent,
};
use serde_json::Value;
use tokio::sync::broadcast;

use crate::logging::Logger;

const MAX_TLS_COMPAT_EVENTS: usize = 64;

/// 追踪 TLS Pinning / 客户端拒信本地 CA 等兼容性握手失败事件（绝不绕过 Pinning）。
#[derive(Debug, Default)]
pub struct TlsCompatibilityTracker {
    events: Mutex<VecDeque<TlsPinningHostEvent>>,
}

impl TlsCompatibilityTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_event(&self, item: TlsPinningHostEvent) {
        let Ok(mut guard) = self.events.lock() else {
            return;
        };
        if guard.len() >= MAX_TLS_COMPAT_EVENTS {
            guard.pop_front();
        }
        guard.push_back(item);
    }

    pub fn observe_sink_event(&self, event: &str, fields: &Value) {
        if event != "mitm_tls_failed" {
            return;
        }
        let host = fields
            .get("host")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let port = fields
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(443);
        let app = fields
            .get("app")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && *s != "unknown")
            .map(ToOwned::to_owned);
        let classification = fields
            .get("classification")
            .and_then(Value::as_str)
            .unwrap_or("tls_handshake_error")
            .to_string();
        let detail = fields
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("tls handshake failed")
            .to_string();
        let action = fields
            .get("suggested_action")
            .and_then(Value::as_str)
            .unwrap_or("safe_passthrough_never_bypass_pinning")
            .to_string();
        self.record_event(TlsPinningHostEvent {
            host,
            port,
            app,
            classification,
            detail,
            action,
            observed_at: now_unix_ms() as f64 / 1000.0,
        });
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<TlsPinningHostEvent> {
        self.events
            .lock()
            .map(|guard| guard.iter().rev().cloned().collect())
            .unwrap_or_default()
    }
}

/// ring 容量（回放窗口）。
pub const EVENT_RING_CAPACITY: usize = 4096;

/// `events.jsonl` 单文件轮转上限（10 MiB）。
pub const MAX_EVENT_LOG_BYTES: u64 = 10 * 1024 * 1024;
/// 最多保留的轮转备份数（`.1`..`.5`）。
pub const MAX_EVENT_LOG_BACKUPS: usize = 5;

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

/// 非 UI 后台事件订阅守卫（如 `GET /api/mcp` SSE）：接收事件但不计入“在线审批 UI”数量。
pub struct BackgroundEventSubscription {
    pub rx: broadcast::Receiver<StoredEvent>,
    counter: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for BackgroundEventSubscription {
    fn drop(&mut self) {
        self.counter
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// 事件总线（ring + broadcast）。
pub struct EventBus {
    capacity: usize,
    state: Mutex<BusState>,
    tx: broadcast::Sender<StoredEvent>,
    background_subscribers: std::sync::Arc<std::sync::atomic::AtomicUsize>,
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
            background_subscribers: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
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

    /// 订阅实时流（接收订阅之后的事件；用于桌面审批端 `/api/events`）。
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<StoredEvent> {
        self.tx.subscribe()
    }

    /// 订阅后台事件流（如 `GET /api/mcp` SSE）：不计入 `subscriber_count()`，避免 headless 客户端被误判为桌面审批 UI 在线。
    #[must_use]
    pub fn subscribe_background(&self) -> BackgroundEventSubscription {
        self.background_subscribers
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        BackgroundEventSubscription {
            rx: self.tx.subscribe(),
            counter: std::sync::Arc::clone(&self.background_subscribers),
        }
    }

    /// 当前活跃交互式实时事件订阅者数量（用于判断桌面审批端是否在线）。
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        let bg = self
            .background_subscribers
            .load(std::sync::atomic::Ordering::Acquire);
        self.tx.receiver_count().saturating_sub(bg)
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

#[derive(Debug)]
struct EventLogWriter {
    file: Option<std::fs::File>,
    written_bytes: u64,
}

/// gateway `EventSink` 桥：事件词 → `RuntimeEvent`（source 按 `role` 字段
/// 映射）+ ring/broadcast + events.jsonl（0600 追加，按体积轮转）。
pub struct BridgeSink {
    bus: std::sync::Arc<EventBus>,
    logger: std::sync::Arc<Logger>,
    jsonl_path: std::path::PathBuf,
    max_file_bytes: u64,
    jsonl: Mutex<EventLogWriter>,
    tls_compat: Option<std::sync::Arc<TlsCompatibilityTracker>>,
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
        Self::with_max_bytes(bus, logger, jsonl_path, MAX_EVENT_LOG_BYTES)
    }

    /// 构造并指定单文件轮转阈值（测试用）。
    #[must_use]
    pub fn with_max_bytes(
        bus: std::sync::Arc<EventBus>,
        logger: std::sync::Arc<Logger>,
        jsonl_path: std::path::PathBuf,
        max_file_bytes: u64,
    ) -> Self {
        let file = open_private_append(&jsonl_path);
        let written_bytes = file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        Self {
            bus,
            logger,
            jsonl_path,
            max_file_bytes: max_file_bytes.max(1024),
            jsonl: Mutex::new(EventLogWriter {
                file,
                written_bytes,
            }),
            tls_compat: None,
        }
    }

    #[must_use]
    pub fn with_tls_compat(mut self, tracker: std::sync::Arc<TlsCompatibilityTracker>) -> Self {
        self.tls_compat = Some(tracker);
        self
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

fn open_private_append(path: &std::path::Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .ok()
}

fn rotate_event_logs(path: &std::path::Path) -> Option<std::fs::File> {
    for idx in (1..=MAX_EVENT_LOG_BACKUPS).rev() {
        let target = rotated_path(path, idx);
        if idx == MAX_EVENT_LOG_BACKUPS {
            let _ = std::fs::remove_file(&target);
        }
        let src = if idx == 1 {
            path.to_path_buf()
        } else {
            rotated_path(path, idx - 1)
        };
        if src.exists() {
            let _ = std::fs::rename(&src, &target);
        }
    }
    open_private_append(path)
}

fn rotated_path(base: &std::path::Path, idx: usize) -> std::path::PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(format!(".{idx}"));
    std::path::PathBuf::from(os)
}

/// 统计 `logs_dir` 下 `events.jsonl*` 占据的总磁盘字节数。
#[must_use]
pub fn events_disk_bytes(logs_dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "events.jsonl" || name.starts_with("events.jsonl.") {
            total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
        }
    }
    total
}

/// 按从旧到新顺序删除已轮转的历史事件文件（保留当前活动的 `events.jsonl`）。
pub fn prune_rotated_events(logs_dir: &std::path::Path, target_free: u64) -> u64 {
    if target_free == 0 {
        return 0;
    }
    let base = logs_dir.join("events.jsonl");
    let mut freed = 0u64;
    for idx in (1..=MAX_EVENT_LOG_BACKUPS).rev() {
        if freed >= target_free {
            break;
        }
        let path = rotated_path(&base, idx);
        if let Ok(meta) = std::fs::metadata(&path)
            && std::fs::remove_file(&path).is_ok()
        {
            freed = freed.saturating_add(meta.len());
        }
    }
    freed
}

impl qioqio_gateway::events::EventSink for BridgeSink {
    fn emit(&self, event: &str, fields: Value) {
        if let Some(tracker) = &self.tls_compat {
            tracker.observe_sink_event(event, &fields);
        }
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
        let mut encoded = serde_json::to_string(&record).unwrap_or_default();
        encoded.push('\n');
        let bytes = encoded.as_bytes();
        if let Ok(mut guard) = self.jsonl.lock() {
            if guard.written_bytes > 0
                && guard.written_bytes.saturating_add(bytes.len() as u64) > self.max_file_bytes
            {
                guard.file = None;
                guard.file = rotate_event_logs(&self.jsonl_path);
                guard.written_bytes = 0;
            }
            if let Some(file) = guard.file.as_mut() {
                use std::io::Write;
                if file.write_all(bytes).is_ok() {
                    guard.written_bytes = guard.written_bytes.saturating_add(bytes.len() as u64);
                }
            }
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

    #[test]
    fn event_log_rotates_and_prunes_backups() {
        let temp = std::env::temp_dir().join(format!(
            "qioqio-daemon-events-rot-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&temp).unwrap();
        let bus = std::sync::Arc::new(EventBus::default());
        let logger = std::sync::Arc::new(Logger::new(LogLevel::Error, ""));
        let sink = BridgeSink::with_max_bytes(bus, logger, temp.join("events.jsonl"), 1024);
        for i in 0..40 {
            sink.emit(
                "decision",
                serde_json::json!({"role": "mitm", "n": i, "pad": "x".repeat(120)}),
            );
        }
        assert!(temp.join("events.jsonl").exists());
        assert!(temp.join("events.jsonl.1").exists());
        assert!(!temp.join("events.jsonl.6").exists());
        let before = events_disk_bytes(&temp);
        assert!(before > 0);
        let freed = prune_rotated_events(&temp, before);
        assert!(freed > 0);
        assert!(temp.join("events.jsonl").exists(), "active log must stay");
        assert!(!temp.join("events.jsonl.1").exists());
        std::fs::remove_dir_all(&temp).unwrap();
    }
}
