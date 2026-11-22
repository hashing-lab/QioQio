//! 连接元数据事件（契约 §1.12 RuntimeEvent 的 source=frontend/mitm 来源）。
//!
//! 隐私边界：只记录 host/port/decision/endpoint_id/字节数等元数据；
//! 绝不记录 prompt、Authorization、Cookie、内部 token 值或 body。

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// 事件出口（daemon 写 JSONL / 转发 RuntimeEvent；测试用 [`CaptureSink`]）。
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, event: &str, fields: Value);
}

/// 丢弃一切事件。
#[derive(Debug, Default)]
pub struct NoopSink;

impl EventSink for NoopSink {
    fn emit(&self, _event: &str, _fields: Value) {}
}

/// 内存收集器（测试断言 + daemon 调试用）。
#[derive(Debug, Default)]
pub struct CaptureSink {
    events: Mutex<Vec<(String, Value)>>,
}

impl CaptureSink {
    /// 快照当前事件（event 名, 字段）。
    pub fn snapshot(&self) -> Vec<(String, Value)> {
        self.events
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 是否存在指定事件（可带字段子集断言）。
    pub fn contains(&self, event: &str) -> bool {
        self.snapshot().iter().any(|(name, _)| name == event)
    }
}

impl EventSink for CaptureSink {
    fn emit(&self, event: &str, fields: Value) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push((event.to_string(), fields));
        }
    }
}

/// 连接 id（archive 形状 `conn-` + 12 hex）。
pub fn new_connection_id() -> String {
    let simple = uuid::Uuid::new_v4().simple().to_string();
    format!("conn-{}", &simple[..12])
}

/// Unix 秒（f64，policy freeze 时钟）。
pub fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_sink_records_and_queries() {
        let sink = CaptureSink::default();
        sink.emit("decision", serde_json::json!({"decision": "passthrough"}));
        sink.emit("ready", serde_json::json!({"ok": true}));
        assert!(sink.contains("decision"));
        assert!(sink.contains("ready"));
        assert!(!sink.contains("connection.closed"));
        assert_eq!(sink.snapshot().len(), 2);
    }

    #[test]
    fn connection_ids_are_unique() {
        let a = new_connection_id();
        let b = new_connection_id();
        assert!(a.starts_with("conn-"));
        assert_ne!(a, b);
        assert_eq!(a.len(), "conn-".len() + 12);
    }
}
