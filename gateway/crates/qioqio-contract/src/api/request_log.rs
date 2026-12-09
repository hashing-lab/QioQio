//! Request logs, flow metadata, and log storage types.

use super::agents::IngressMode;
use super::babeltele::BabelTeleMetrics;
use super::middleware::MiddlewareTraceEntry;
use super::network_observation::ApplicationAttribution;
use super::routing::{AttemptRecord, RequestAffinityInfo, RoutingExplanation};
use super::tls::{EgressTlsExecutionInfo, IngressTlsInfo};
use serde::{Deserialize, Serialize};

/* ------------------------------------------------------------------ */
/* 1.10 RequestLog / FlowRecord（仅元数据）                             */
/* ------------------------------------------------------------------ */

/// 请求终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    Streaming,
    Ok,
    Error,
    Tunnel,
}

/// 请求策略（Exclude inherit）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStrategy {
    Route,
    Keep,
    Passthrough,
    Bypass,
}

/// 评估轨迹单步（唯一 PolicyEvaluator 输出；契约 §1.10 `trace`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceStep {
    pub rule_id: String,
    pub name: String,
    pub matched: bool,
    pub note: String,
}

/// 一条 [`TraceStep`] 的轨迹序列。
pub type DecisionTrace = Vec<TraceStep>;

/// usage 质量：上游真实值或本地估算（估算必须标记，ARCH §10）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageQuality {
    Upstream,
    Estimated,
}

/// token 用量（仅计数，不含任何正文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cached: u64,
    pub quality: UsageQuality,
    /// 估算方法说明（quality=estimated 时建议填写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

impl Usage {
    /// 无 method 的便捷构造。
    pub fn counts(tokens_in: u64, tokens_out: u64, cached: u64, quality: UsageQuality) -> Self {
        Self {
            tokens_in,
            tokens_out,
            cached,
            quality,
            method: None,
        }
    }
}

/// provider fallback 记录（只在请求提交上游前发生）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackInfo {
    pub from: String,
    pub to: String,
    pub reason: String,
}

/// 头部键值对（保序、保留重复头；开发模式记录用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderPair {
    pub name: String,
    pub value: String,
}

/// 开发模式（settings `devMode`）下由网关采集的完整请求/响应字段。
///
/// 凭据值按 settings `redact` 掩码为可辨认指纹（`redact=false` 时原样
/// 保留）；正文不受本类型影响（[`RequestLog::request_body`] /
/// [`RequestLog::response_body`] 在开发模式下不截断）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevCapture {
    /// 请求行 query（不含 `?`；无 query = 缺席）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// 实际发往上游的 URL（route 后指向 provider；keep = origin）。
    pub upstream_url: String,
    /// 客户端 → 网关的请求头（原始）。
    pub request_headers: Vec<HeaderPair>,
    /// 网关 → 上游的请求头（route 改写 / 凭据注入 / 清洗之后）。
    pub upstream_request_headers: Vec<HeaderPair>,
    /// 上游 → 网关的响应头（hop-by-hop 清洗后的端到端头）。
    pub response_headers: Vec<HeaderPair>,
}

/// 开发模式附加字段（挂在 [`RequestLog::dev`]；默认模式 JSON 缺席）：
/// FlowRecord 里未进默认映射的元数据 + [`DevCapture`]（同层展开）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestLogDev {
    /// 决策原因（PolicyEvaluator reason）。
    pub reason: String,
    /// 网关内部说明 / 错误形状（metadata-only）。
    pub detail: String,
    /// 模型来源（rule|manual|session|application|endpoint|default|keep）。
    pub model_source: String,
    pub adapter: String,
    pub connection_id: String,
    /// `frontend` | `mitm`。
    pub listener: String,
    /// 响应是 SSE 流。
    pub streaming: bool,
    /// SSE 首个完整事件时延（毫秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_event_ms: Option<u64>,
    /// 转发上游的请求体字节数。
    pub bytes_to_upstream: u64,
    /// 回给客户端的响应体字节数。
    pub bytes_to_client: u64,
    #[serde(flatten)]
    pub capture: DevCapture,
}

/// 默认日志磁盘空间上限（5 GiB = 5120 MiB）。
pub const DEFAULT_LOG_STORAGE_LIMIT_MB: u32 = 5120;
/// 最小可配置日志磁盘上限（64 MiB）。
pub const MIN_LOG_STORAGE_LIMIT_MB: u32 = 64;
/// 最大可配置日志磁盘上限（1 TiB）。
pub const MAX_LOG_STORAGE_LIMIT_MB: u32 = 1_048_576;

pub(super) fn default_log_storage_limit_mb() -> u32 {
    DEFAULT_LOG_STORAGE_LIMIT_MB
}

/// 从正文 JSON 中剥离并独立存储的大文件 / Base64 媒体引用（允许在配额淘汰时优先丢失）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaRef {
    pub sha256: String,
    /// `"request"` | `"response"`。
    pub side: String,
    pub mime: String,
    pub raw_bytes: u64,
    pub stored_bytes: u64,
    #[serde(default)]
    pub evicted: bool,
}

/// 请求/响应文本正文存储元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BodyStorageMeta {
    pub raw_bytes: u64,
    pub stored_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub evicted: bool,
    #[serde(default)]
    pub binary_omitted: bool,
}

/// 日志与正文磁盘存储占用统计（`GET /api/storage`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStats {
    pub limit_bytes: u64,
    pub total_bytes: u64,
    pub meta_bytes: u64,
    pub text_bodies_bytes: u64,
    pub media_bytes: u64,
    pub events_bytes: u64,
    pub request_count: u64,
    pub text_body_count: u64,
    pub media_count: u64,
    pub evicted_body_count: u64,
    pub evicted_media_count: u64,
}

/// 清理结果（`POST /api/storage/clear-*`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageClearResult {
    pub freed_bytes: u64,
    pub cleared_items: u64,
    pub stats: StorageStats,
}

/// 单条请求的有序生命周期事件（Stage 09 Event Stream；仅含元数据与时间偏移）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestTimelineEvent {
    pub offset_ms: u64,
    pub kind: String,
    pub detail: String,
}

/// 请求日志：元数据 + 正文（settings `storeBodies`，默认开、64KiB/侧截断）
/// 以及开发模式字段（settings `devMode`）。头部/query 里的凭据值按
/// settings `redact` 掩码（默认开）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestLog {
    pub id: String,
    /// unix ms。
    pub ts: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// 来源展示名（稳定身份 + 展示名）。
    pub agent_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    pub host: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    pub original_model: Option<String>,
    pub actual_model: Option<String>,
    pub provider: String,
    pub strategy: RequestStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_name: Option<String>,
    /// 唯一 PolicyEvaluator 输出。
    pub trace: DecisionTrace,
    pub status: RequestStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<FallbackInfo>,
    pub request_modified: bool,
    /// 请求正文（settings `storeBodies` 开启时出现；默认 64KiB 截断带标记，
    /// `devMode` 下不截断。2026-11-23 用户决策默认开启）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<String>,
    /// 响应正文（同上；流式为分片累计）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body: Option<String>,
    /// 开发模式附加字段（settings `devMode` 开启时出现；默认模式 JSON 缺席）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<RequestLogDev>,
    /// 请求正文存储元数据（大小/截断/配额淘汰/二进制省略）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body_meta: Option<BodyStorageMeta>,
    /// 响应正文存储元数据。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body_meta: Option<BodyStorageMeta>,
    /// 已从正文 JSON 剥离的大文件 / Base64 媒体引用（独立目录，可单独清理）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_refs: Vec<MediaRef>,
    /// 实验性 BabelTele 上下文压缩与解码观测元数据（默认关闭；不含原文或凭据）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babel_tele: Option<BabelTeleMetrics>,
    /// 入站客户端 TLS ClientHello 被动指纹采集元数据（不存放原始 ClientHello 字节）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_tls: Option<IngressTlsInfo>,
    /// Egress TLS / HTTP2 Profile 执行情况（默认 standard 可缺席；不与入站 JA4 混淆）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_tls_profile: Option<EgressTlsExecutionInfo>,
    /// 融合应用归因视图（强本地归因 > 手工绑定 > 单义指纹 > 共享冲突/未知）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_attribution: Option<ApplicationAttribution>,
    /// Stage 05：Session Affinity 命中与来源详情。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_info: Option<RequestAffinityInfo>,
    /// Stage 05：Retry / Failover 尝试序列与原因记录。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry_attempts: Vec<AttemptRecord>,
    /// Stage 06：请求级 Middleware 执行轨迹（含耗时、状态与脱敏审计摘要，不含敏感正文）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub middleware_trace: Vec<MiddlewareTraceEntry>,
    /// Stage 08：连接/请求建立时绑定的上游链路快照（如 direct / http://... / socks5://...）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_path: Option<String>,
    /// Stage 08：连接/请求创建时所属上游配置 Epoch（切换上游后不重写旧连接归属）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_epoch: Option<u64>,
    /// Stage 09：请求传输协议（sse | http | ws | tunnel）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// Stage 09：是否为流式响应。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    /// Stage 09：标准化错误分类（如 auth_failed / rate_limited / timeout / upstream_http_5xx）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_category: Option<String>,
    /// Stage 09：真实价格表 + 真实用量算出的估算费用（缺失价格或缺失用量时恒为 None → Unknown）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_estimate: Option<f64>,
    /// Stage 09：可追溯会话 ID（来自显式 Header / Launch Session / Affinity / 本地推断）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Stage 09：会话来源分类（explicit_header | protocol_session_id | launch_session | local_inferred）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_source: Option<String>,
    /// Stage 09：完整路由决策解释（候选列表、过滤原因、排序权重等，缺席时不编造）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_explanation: Option<RoutingExplanation>,
    /// Stage 09：按时间顺序排列的请求生命周期事件流。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<RequestTimelineEvent>,
}

impl RequestLog {
    /// 判断当前请求是否为模型调用请求（区别于 pre-TLS CONNECT 隧道、MCP、
    /// 静态资源/遥测等普通非推理 HTTP 流量）。
    #[must_use]
    pub fn is_model_invocation(&self) -> bool {
        if self.status == RequestStatus::Tunnel {
            return false;
        }
        if self
            .method
            .as_deref()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("CONNECT"))
        {
            return false;
        }
        self.endpoint_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
            || self
                .original_model
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty())
            || self
                .actual_model
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty())
            || self.usage.is_some()
    }

    /// 列表视图：剥掉重载荷（正文 + 开发模式字段），只留元数据。
    /// 完整记录走 `GET /api/requests/{id}`。
    #[must_use]
    pub fn without_payload(mut self) -> Self {
        self.request_body = None;
        self.response_body = None;
        self.dev = None;
        self.request_body_meta = None;
        self.response_body_meta = None;
        self.media_refs.clear();
        self
    }
}

/// 连接级 flow 记录（元数据：tunnel/raw 透传也如实留痕；契约 §1.12 evidence
/// 的 "flow id" 指向这类记录）。请求/响应正文只在 storeBodies 开启时出现在
/// RequestLog（本类型不含正文）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowRecord {
    pub id: String,
    /// unix ms。
    pub ts: u64,
    /// `tunnel`（raw tunnel/CONNECT）或 `http`（MITM 后可见请求行）。
    pub kind: FlowKind,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_mode: Option<IngressMode>,
    /// 评估结论（bypass/passthrough 时无 endpointId）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
}

/// flow 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowKind {
    Tunnel,
    Http,
}
