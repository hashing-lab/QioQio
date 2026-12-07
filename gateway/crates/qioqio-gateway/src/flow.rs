//! FlowRecord / FlowSink：供 daemon `/api/requests` 消费的请求级记录。
//!
//! 隐私边界（2026-11-23 用户决策修订）：请求/响应**正文**默认捕获
//! （settings `storeBodies`，64KiB/侧截断）；头部与 query 只在开发模式
//! （settings `devMode`）下经 [`DevCapture`] 入记录，其中凭据值按
//! settings `redact` 掩码（[`crate::redact`]）。关闭 `storeBodies`
//! （且未开 `devMode`）时 FlowRecord 回到纯元数据（host/port/path/
//! decision/provider/model/字节数/时序/usage 计数）。

use std::sync::Mutex;

use serde::Serialize;

use qioqio_contract::{DevCapture, FallbackInfo, TraceStep, Usage};

pub use qioqio_contract::FlowKind;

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

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// 一次被网关处理的 LLM 请求的元数据记录。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowRecord {
    pub connection_id: String,
    /// `frontend` | `mitm`。
    pub listener: &'static str,
    /// `tunnel`（pre-TLS raw CONNECT，无 HTTP 语义）| `http`（MITM 终止的
    /// 请求行）。缺省 `http`（既有 MITM 记录不感知该字段）。
    pub kind: FlowKind,
    pub endpoint_id: String,
    pub adapter: String,
    /// canonical 决策词（route|keep|passthrough|bypass）。
    pub decision: String,
    pub reason: String,
    /// 命中的路由规则 id（无规则/未命中 = 空串；default 命中 = "default"）。
    pub selected_rule_id: String,
    /// 命中规则的展示名（空串 = 未命中任何规则）。
    pub rule_name: String,
    /// 唯一 PolicyEvaluator 的评估轨迹（metadata-only：rule id/名/命中/说明）。
    pub trace: Vec<TraceStep>,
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
    /// 仅元数据的说明（绝不包含凭据）。
    pub detail: String,
    /// 请求正文预览（settings `storeBodies` 开启时；超限截断带标记）。
    /// 2026-11-23 用户决策：正文默认落盘；`devMode` 下不截断。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<String>,
    /// 响应正文预览（累计流式分片；超限截断带标记）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body: Option<String>,
    /// 开发模式采集（settings `devMode`）：query / 三组头部 / 实际上游 URL；
    /// 默认模式 None。隧道行（无 HTTP 语义）恒 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<DevCapture>,
    /// 请求体标准化 MIME。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_content_type: Option<String>,
    /// 响应体标准化 MIME。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_content_type: Option<String>,
    /// 请求体为二进制/multipart 大文件时已跳过文本捕获。
    #[serde(default, skip_serializing_if = "is_false")]
    pub request_binary_omitted: bool,
    /// 响应体为二进制大文件时已跳过文本捕获。
    #[serde(default, skip_serializing_if = "is_false")]
    pub response_binary_omitted: bool,
    /// 请求体文本预览是否已达捕获上限被截断。
    #[serde(default, skip_serializing_if = "is_false")]
    pub request_body_truncated: bool,
    /// 响应体文本预览是否已达捕获上限被截断。
    #[serde(default, skip_serializing_if = "is_false")]
    pub response_body_truncated: bool,
    /// 实验性 BabelTele 上下文优化观测元数据（默认 None）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babel_tele: Option<qioqio_contract::BabelTeleMetrics>,
    /// 入站客户端 TLS ClientHello 被动指纹观测（不含原始握手字节）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_tls: Option<qioqio_contract::IngressTlsInfo>,
    /// Egress TLS / HTTP2 Profile 执行情况（默认 standard 可缺席）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_tls_profile: Option<qioqio_contract::EgressTlsExecutionInfo>,
    /// 强本地归因来源（SocketAttribution / ConsoleLaunch / CliWrapper / Unknown；绝不由弱 TLS 指纹填充）。
    #[serde(default)]
    pub identity_source: qioqio_contract::AttributionSource,
    /// 强本地归因置信度。
    #[serde(default)]
    pub identity_confidence: qioqio_contract::AttributionConfidence,
    /// `AppIdentity::stable_key()` 的非 `unknown` 表示；策略与历史统计使用，绝不含 TLS 指纹。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub identity_key: String,
    /// 由本机进程/socket 解析得到的对端 PID（仅本地元数据）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_pid: Option<u32>,
    /// Stage 06：Gateway Middleware 执行轨迹（含耗时、状态与审计摘要）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub middleware_trace: Vec<qioqio_contract::MiddlewareTraceEntry>,
    /// Stage 08：请求/连接创建时绑定的上游链路展示（如 direct / http://127.0.0.1:7890 / socks5://...）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_path: Option<String>,
    /// Stage 08：请求/连接创建时所属的上游配置 Epoch（上游切换不溯及已有连接）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_epoch: Option<u64>,
    /// Phase 2：Web 流量轻量 Origin 主机（仅 host，不含路径/查询/凭据）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_host: Option<String>,
    /// Phase 2：Web 流量轻量 Referer 主机（仅 host，不含路径/查询/凭据）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referer_host: Option<String>,
    /// Phase 2：轻量客户端 User-Agent 家族（如 chrome / safari / arc / curl）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent_family: Option<String>,
}

/// 从强身份构造随 `FlowRecord` 传递的稳定键（`"unknown"` 折为空串）。
#[must_use]
pub fn identity_key_for_flow(identity: &qioqio_policy::AppIdentity) -> String {
    let key = identity.stable_key();
    if key == "unknown" { String::new() } else { key }
}

impl Default for FlowRecord {
    fn default() -> Self {
        Self {
            connection_id: String::new(),
            listener: "mitm",
            kind: FlowKind::Http,
            endpoint_id: String::new(),
            adapter: String::new(),
            decision: String::new(),
            reason: String::new(),
            selected_rule_id: String::new(),
            rule_name: String::new(),
            trace: Vec::new(),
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
            request_body: None,
            response_body: None,
            dev: None,
            request_content_type: None,
            response_content_type: None,
            request_binary_omitted: false,
            response_binary_omitted: false,
            request_body_truncated: false,
            response_body_truncated: false,
            babel_tele: None,
            ingress_tls: None,
            egress_tls_profile: None,
            identity_source: qioqio_contract::AttributionSource::Unknown,
            identity_confidence: qioqio_contract::AttributionConfidence::Unknown,
            identity_key: String::new(),
            client_pid: None,
            middleware_trace: Vec::new(),
            upstream_path: None,
            upstream_epoch: None,
            origin_host: None,
            referer_host: None,
            user_agent_family: None,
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
    fn record_with_babeltele_metrics_stays_metadata_only() {
        let mut record = sample();
        record.babel_tele = Some(qioqio_contract::BabelTeleMetrics {
            mode: qioqio_contract::BabelTeleMode::Decoder,
            compression_backend: qioqio_contract::BabelTeleCompressionBackend::Llm,
            effective_mode: "decoder".into(),
            compressed: true,
            compressed_segments: 2,
            skipped_segments: 3,
            skip_reasons: vec![
                "latest_user_turn".into(),
                "role_protected".into(),
                "tool_schema_or_call".into(),
                "cache_boundary".into(),
                "no_safe_note_slot".into(),
                "below_llm_threshold".into(),
            ],
            original_estimated_tokens: 200,
            compressed_estimated_tokens: 90,
            protocol_note_estimated_tokens: 35,
            net_estimated_saved_tokens: 75,
            saved_ratio: 0.55,
            compile_duration_ms: 1,
            cache_hits: 0,
            cache_misses: 2,
            anchors_total: 8,
            anchors_preserved: 8,
            anchor_fallback_count: 0,
            compressor_executed: true,
            compressor_calls: 1,
            compressor_status: "executed".into(),
            compressor_reasoning_status: Some("disabled_param".into()),
            compressor_tokens_in: Some(120),
            compressor_tokens_out: Some(50),
            compressor_usage_quality: Some(UsageQuality::Upstream),
            compressor_duration_ms: Some(80),
            compressor_cost_estimate: None,
            decoder_executed: true,
            decoder_status: "executed".into(),
            decoder_reason: None,
            decoder_reasoning_status: Some("disabled_param".into()),
            decoder_tokens_in: Some(40),
            decoder_tokens_out: Some(60),
            decoder_usage_quality: Some(UsageQuality::Upstream),
            decoder_duration_ms: Some(150),
            decoder_cost_estimate: None,
        });
        let json = serde_json::to_string(&record).unwrap();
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
                "flow record with babeltele must never carry {banned}: {json}"
            );
        }
    }

    #[test]
    fn rule_identity_and_trace_serialize_metadata_only() {
        let mut record = sample();
        record.selected_rule_id = "rule-demo".to_string();
        record.rule_name = "Demo rule".to_string();
        record.trace = vec![
            qioqio_contract::TraceStep {
                rule_id: "rule-demo".to_string(),
                name: "Demo rule".to_string(),
                matched: true,
                note: "matched: endpoint=ep-anthropic model=claude-*".to_string(),
            },
            qioqio_contract::TraceStep {
                rule_id: "endpoint-registry".to_string(),
                name: "Endpoint registry".to_string(),
                matched: false,
                note: "no enabled endpoint route for api.anthropic.com".to_string(),
            },
        ];
        let json = serde_json::to_string(&record).unwrap();
        // 规则身份与轨迹按契约 camelCase 落盘。
        assert!(json.contains("\"selectedRuleId\":\"rule-demo\""), "{json}");
        assert!(json.contains("\"ruleName\":\"Demo rule\""), "{json}");
        assert!(json.contains("\"ruleId\":\"rule-demo\""), "{json}");
        assert!(json.contains("\"matched\":true"), "{json}");
        // 轨迹 note 只含 host/rule/app/model 元数据——无正文/凭据通道。
        for banned in [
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
                "flow trace must never carry {banned}: {json}"
            );
        }
        // 缺省记录：空串/空轨迹（既有构造点走 ..default 不受影响）。
        let empty = serde_json::to_string(&FlowRecord::default()).unwrap();
        assert!(empty.contains("\"selectedRuleId\":\"\""), "{empty}");
        assert!(empty.contains("\"trace\":[]"), "{empty}");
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
    fn tunnel_record_is_metadata_only_and_snake_case_kind() {
        let tunnel = FlowRecord {
            connection_id: "conn-t1".to_string(),
            listener: "frontend",
            kind: FlowKind::Tunnel,
            decision: "passthrough".to_string(),
            reason: "unknown_endpoint".to_string(),
            method: "CONNECT".to_string(),
            host: "open.bigmodel.cn".to_string(),
            port: 443,
            app: "claude".to_string(),
            status: 200,
            duration_ms: 1500,
            bytes_to_upstream: 320,
            bytes_to_client: 1024,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        };
        let json = serde_json::to_string(&tunnel).unwrap();
        assert!(json.contains("\"kind\":\"tunnel\""), "{json}");
        assert!(json.contains("\"method\":\"CONNECT\""), "{json}");
        // 缺省 kind = http（既有 MITM 记录序列化不变）。
        let http_json = serde_json::to_string(&sample()).unwrap();
        assert!(http_json.contains("\"kind\":\"http\""), "{http_json}");
        // 元数据之外无任何正文/凭据通道。
        for banned in ["prompt", "authorization", "cookie", "apiKey", "\"body\""] {
            assert!(
                !json
                    .to_ascii_lowercase()
                    .contains(&banned.to_ascii_lowercase()),
                "tunnel record must never carry {banned}: {json}"
            );
        }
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
