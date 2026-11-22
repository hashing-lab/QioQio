//! FlowRecord / FlowSink：供 daemon `/api/requests` 消费的请求级元数据记录。
//!
//! 隐私边界（ARCH §10）：FlowRecord 只有连接与决策元数据（host/port/path/
//! decision/provider/model/字节数/时序/usage 计数）——**没有**任何字段能
//! 携带 prompt、响应正文、Authorization、Cookie、API Key 或内部 token。
//! 日志与事件同样只写元数据。

use std::sync::Mutex;

use serde::Serialize;

use qioqio_contract::{FallbackInfo, Usage};

/// 请求终态（唯一终态语义；取消与失败不混入 completed）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowOutcome {
    /// 完整完成（上游响应流走完）。
    Completed,
    /// 客户端在完成前断开（upstream 取消随之发生）。
    ClientCancelled,
    /// 上游/协议层失败。
    UpstreamError,
    /// 握手/网关显式拒绝（如 unsupported adapter 的 501）。
    Rejected,
}

/// 一次被网关处理的 LLM 请求的元数据记录。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowRecord {
    pub connection_id: String,
    /// `frontend` | `mitm`。
    pub listener: &'static str,
    pub endpoint_id: String,
    pub adapter: String,
    /// canonical 决策词（route|keep|passthrough|bypass）。
    pub decision: String,
    pub reason: String,
    pub method: String,
    pub host: String,
    pub port: u16,
    /// 仅 path（不含 query）。
    pub path: String,
    pub app: String,
    pub session_id: String,
    pub original_model: String,
    pub actual_model: String,
    /// 模型来源（rule|manual|session|application|endpoint|default|keep）。
    pub model_source: String,
    pub provider: String,
    pub fallback: Option<FallbackInfo>,
    pub request_modified: bool,
    pub status: u16,
    /// 响应是 SSE 流。
    pub streaming: bool,
    /// 上游首字节时延（TTFT，毫秒；未收到字节 = None）。
    pub ttft_ms: Option<u64>,
    /// SSE 首个完整事件时延（毫秒）。
    pub first_event_ms: Option<u64>,
    /// 总耗时（毫秒）。
    pub duration_ms: u64,
    /// 转发上游的请求体字节数。
    pub bytes_to_upstream: u64,
    /// 回给客户端的响应体字节数。
    pub bytes_to_client: u64,
    /// token 用量（仅计数；来自真实 upstream 解析，缺席不编造）。
    pub usage: Option<Usage>,
    pub outcome: FlowOutcome,
    /// 仅元数据的说明（绝不包含请求/响应内容或凭据）。
    pub detail: String,
}

impl Default for FlowRecord {
    fn default() -> Self {
        Self {
            connection_id: String::new(),
            listener: "mitm",
            endpoint_id: String::new(),
            adapter: String::new(),
            decision: String::new(),
            reason: String::new(),
            method: String::new(),
            host: String::new(),
            port: 0,
            path: String::new(),
            app: String::new(),
            session_id: String::new(),
            original_model: String::new(),
            actual_model: String::new(),
            model_source: String::new(),
            provider: String::new(),
            fallback: None,
            request_modified: false,
            status: 0,
            streaming: false,
            ttft_ms: None,
            first_event_ms: None,
            duration_ms: 0,
            bytes_to_upstream: 0,
            bytes_to_client: 0,
            usage: None,
            outcome: FlowOutcome::Completed,
            detail: String::new(),
        }
    }
}

/// Flow 记录出口（daemon 注入实现写 store；测试注入内存收集器）。
pub trait FlowSink: Send + Sync + 'static {
    fn record(&self, record: FlowRecord);
}

/// 内存收集器（测试断言 + daemon 调试）。
#[derive(Debug, Default)]
pub struct FlowRecorder {
    records: Mutex<Vec<FlowRecord>>,
}

impl FlowRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// 已记录快照（按记录顺序）。
    pub fn snapshot(&self) -> Vec<FlowRecord> {
        self.records
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.records.lock().map(|guard| guard.len()).unwrap_or(0)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl FlowSink for FlowRecorder {
    fn record(&self, record: FlowRecord) {
        if let Ok(mut guard) = self.records.lock() {
            guard.push(record);
        }
    }
}

/// 丢弃一切 Flow 记录。
#[derive(Debug, Default)]
pub struct NoopFlowSink;

impl FlowSink for NoopFlowSink {
    fn record(&self, _record: FlowRecord) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::UsageQuality;

    fn sample() -> FlowRecord {
        FlowRecord {
            connection_id: "conn-abc123".to_string(),
            endpoint_id: "ep-anthropic".to_string(),
            adapter: "anthropic_messages".to_string(),
            decision: "route".to_string(),
            method: "POST".to_string(),
            host: "api.anthropic.com".to_string(),
            port: 443,
            path: "/v1/messages".to_string(),
            app: "claude".to_string(),
            original_model: "claude-x".to_string(),
            actual_model: "mock-strong".to_string(),
            model_source: "rule".to_string(),
            provider: "mock".to_string(),
            request_modified: true,
            status: 200,
            streaming: true,
            ttft_ms: Some(120),
            duration_ms: 900,
            bytes_to_upstream: 1024,
            bytes_to_client: 4096,
            usage: Some(Usage::counts(25, 7, 3, UsageQuality::Upstream)),
            outcome: FlowOutcome::Completed,
            detail: "route ok".to_string(),
            ..FlowRecord::default()
        }
    }

    #[test]
    fn record_serializes_metadata_only() {
        let json = serde_json::to_string(&sample()).unwrap();
        // 无任何敏感字段通道（"token" 按引号边界检查——tokensIn/tokensOut
        // 是合法 usage 计数字段）。
        for banned in [
            "\"token\"",
            "\"tokenValue\"",
            "prompt",
            "authorization",
            "cookie",
            "apiKey",
            "\"body\"",
            "\"system\"",
            "\"messages\"",
        ] {
            assert!(
                !json
                    .to_ascii_lowercase()
                    .contains(&banned.to_ascii_lowercase()),
                "flow record must never carry {banned}: {json}"
            );
        }
        // 元数据字段齐全。
        assert!(json.contains("\"ttftMs\":120"));
        assert!(json.contains("\"requestModified\":true"));
        assert!(json.contains("\"tokensIn\":25"));
    }

    #[test]
    fn outcome_words_are_snake_case() {
        assert_eq!(
            serde_json::to_value(FlowOutcome::ClientCancelled).unwrap(),
            "client_cancelled"
        );
        assert_eq!(
            serde_json::to_value(FlowOutcome::Completed).unwrap(),
            "completed"
        );
    }

    #[test]
    fn recorder_collects_in_order() {
        let recorder = FlowRecorder::new();
        let mut first = sample();
        first.detail = "first".to_string();
        recorder.record(first);
        let mut second = sample();
        second.detail = "second".to_string();
        recorder.record(second);
        let snapshot = recorder.snapshot();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].detail, "first");
        assert_eq!(snapshot[1].detail, "second");
    }
}
