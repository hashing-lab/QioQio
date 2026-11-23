//! RequestLog 存储 + usage 聚合（daemon `/api/requests`、`/api/usage`）。
//!
//! 数据来源：gateway MITM 的 metadata-only [`FlowRecord`]（经 `FlowSink`
//! 注入）。转换处只映射元数据；`trace`/规则身份随 FlowRecord 原样透传
//!（PolicyEvaluator 输出，note 只含 host/rule/app/model 元数据）。
//! 绝不记录 prompt/Authorization/Cookie/token/body。

use std::collections::VecDeque;
use std::sync::Mutex;

use qioqio_contract::{FlowKind, RequestLog, RequestStatus, RequestStrategy, UsageGroupBy};
use qioqio_gateway::flow::{FlowOutcome, FlowRecord, FlowSink};

/// ring 容量。
pub const REQUEST_RING_CAPACITY: usize = 2048;

#[derive(Debug, Default)]
struct StoreState {
    seq: u64,
    items: VecDeque<(u64, RequestLog)>,
}

/// 请求记录存储（有界 ring；按记录顺序）。
#[derive(Debug, Default)]
pub struct RequestStore {
    state: Mutex<StoreState>,
}

impl RequestStore {
    /// 构造。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&self, mut record: RequestLog) -> u64 {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.seq += 1;
        let seq = guard.seq;
        record.id = format!("req-{seq}");
        if guard.items.len() >= REQUEST_RING_CAPACITY {
            guard.items.pop_front();
        }
        guard.items.push_back((seq, record));
        seq
    }

    /// 最新在前查询。
    ///
    /// 过滤参数与契约 `RequestsQuery` 对齐；`since_id`（`req-<n>`）取更旧的
    /// 记录；`next_since_id` = 本页最旧一条的 id（还有更旧记录时才出现）。
    #[must_use]
    #[allow(clippy::too_many_arguments)] // 与契约查询参数同形
    pub fn query(
        &self,
        limit: u32,
        since_id: Option<&str>,
        agent_id: Option<&str>,
        endpoint_id: Option<&str>,
        status: Option<RequestStatus>,
        modified_only: bool,
        q: Option<&str>,
    ) -> (Vec<RequestLog>, Option<String>) {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let since_seq = since_id.and_then(parse_request_id);
        let needle = q.map(|s| s.to_ascii_lowercase());
        let mut matched: Vec<&(u64, RequestLog)> = guard
            .items
            .iter()
            .rev()
            .filter(|(seq, log)| {
                if let Some(floor) = since_seq
                    && *seq >= floor
                {
                    return false;
                }
                if let Some(agent) = agent_id
                    && log.agent_id.as_deref() != Some(agent)
                {
                    return false;
                }
                if let Some(endpoint) = endpoint_id
                    && log.endpoint_id.as_deref() != Some(endpoint)
                {
                    return false;
                }
                if let Some(want) = status
                    && log.status != want
                {
                    return false;
                }
                if modified_only && !log.request_modified {
                    return false;
                }
                if let Some(needle) = &needle {
                    let haystack = format!(
                        "{} {} {} {} {}",
                        log.host,
                        log.path,
                        log.endpoint_id.as_deref().unwrap_or(""),
                        log.agent_label,
                        log.provider
                    )
                    .to_ascii_lowercase();
                    if !haystack.contains(needle.as_str()) {
                        return false;
                    }
                }
                true
            })
            .collect();
        let take = usize::try_from(limit.max(1)).unwrap_or(50).min(500);
        let has_more = matched.len() > take;
        matched.truncate(take);
        let requests: Vec<RequestLog> = matched.into_iter().map(|(_, log)| log.clone()).collect();
        let next_since_id = if has_more {
            requests.last().map(|log| log.id.clone())
        } else {
            None
        };
        (requests, next_since_id)
    }

    /// 按 id 取单条（`GET /api/requests/{id}`）。
    #[must_use]
    pub fn get(&self, id: &str) -> Option<RequestLog> {
        let want = parse_request_id(id)?;
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .items
            .iter()
            .find(|(seq, _)| *seq == want)
            .map(|(_, log)| log.clone())
    }

    /// usage 聚合（`GET /api/usage`；from/to 为 unix ms 含端点）。
    #[must_use]
    pub fn usage(
        &self,
        from: Option<u64>,
        to: Option<u64>,
        group_by: UsageGroupBy,
    ) -> Vec<UsageBucketAcc> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut buckets: std::collections::BTreeMap<String, UsageBucketAcc> =
            std::collections::BTreeMap::new();
        for (_, log) in &guard.items {
            if let Some(from) = from
                && log.ts < from
            {
                continue;
            }
            if let Some(to) = to
                && log.ts > to
            {
                continue;
            }
            if log.status == RequestStatus::Tunnel {
                // CONNECT 隧道行无 token 语义，也不计入 requests（契约 §1.10：
                // tunnel 行只是连接留痕，不进 usage 聚合）。
                continue;
            }
            let key = group_key(log, group_by);
            let entry = buckets.entry(key).or_default();
            entry.tokens_in += log.usage.as_ref().map(|u| u.tokens_in).unwrap_or(0);
            entry.tokens_out += log.usage.as_ref().map(|u| u.tokens_out).unwrap_or(0);
            entry.cached += log.usage.as_ref().map(|u| u.cached).unwrap_or(0);
            entry.requests += 1;
            if log.status == RequestStatus::Error {
                entry.errors += 1;
            }
        }
        buckets.into_values().collect()
    }

    /// 记录条数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// usage 聚合桶（无 costEstimate：无可靠价格数据，诚实缺席）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageBucketAcc {
    /// 聚合键。
    pub key: String,
    /// 输入 token 合计。
    pub tokens_in: u64,
    /// 输出 token 合计。
    pub tokens_out: u64,
    /// 缓存命中 token 合计。
    pub cached: u64,
    /// 请求数。
    pub requests: u64,
    /// 错误数。
    pub errors: u64,
}

fn group_key(log: &RequestLog, group_by: UsageGroupBy) -> String {
    match group_by {
        UsageGroupBy::Agent => log.agent_label.clone(),
        UsageGroupBy::Endpoint => log
            .endpoint_id
            .clone()
            .unwrap_or_else(|| "unknown".to_string()),
        UsageGroupBy::Provider => {
            if log.provider.is_empty() {
                "unknown".to_string()
            } else {
                log.provider.clone()
            }
        }
        UsageGroupBy::Model => log
            .actual_model
            .clone()
            .or_else(|| log.original_model.clone())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "unknown".to_string()),
    }
}

fn parse_request_id(id: &str) -> Option<u64> {
    id.strip_prefix("req-")?.parse().ok()
}

/// FlowBridge：`FlowSink` → RequestStore（+ `request.completed` 事件）。
pub struct FlowBridge {
    store: std::sync::Arc<RequestStore>,
    bus: std::sync::Arc<crate::events::EventBus>,
}

impl std::fmt::Debug for FlowBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlowBridge").finish_non_exhaustive()
    }
}

impl FlowBridge {
    /// 构造。
    #[must_use]
    pub fn new(
        store: std::sync::Arc<RequestStore>,
        bus: std::sync::Arc<crate::events::EventBus>,
    ) -> Self {
        Self { store, bus }
    }

    /// 存储视图（Control API 查询用）。
    #[must_use]
    pub fn store(&self) -> &RequestStore {
        &self.store
    }
}

impl FlowSink for FlowBridge {
    fn record(&self, record: FlowRecord) {
        let log = flow_to_request_log(&record);
        let seq = self.store.push(log);
        let summary = serde_json::json!({
            "requestId": format!("req-{seq}"),
            "endpointId": record.endpoint_id,
            "host": record.host,
            "provider": record.provider,
            "status": record.status,
        });
        self.bus.publish(
            "request.completed",
            qioqio_contract::RuntimeEventSource::Mitm,
            qioqio_contract::RuntimeEventScope::Request,
            summary,
        );
    }
}

/// FlowRecord → contract RequestLog（纯元数据映射）。
#[must_use]
pub fn flow_to_request_log(record: &FlowRecord) -> RequestLog {
    let strategy = match record.decision.as_str() {
        "route" => RequestStrategy::Route,
        "keep" => RequestStrategy::Keep,
        "bypass" => RequestStrategy::Bypass,
        _ => RequestStrategy::Passthrough,
    };
    let (status, error) = match record.outcome {
        FlowOutcome::Completed => (RequestStatus::Ok, None),
        FlowOutcome::ClientCancelled => (RequestStatus::Error, Some("client_cancelled".into())),
        FlowOutcome::UpstreamError => (RequestStatus::Error, Some("upstream_error".into())),
        FlowOutcome::Rejected => (RequestStatus::Error, Some("rejected".into())),
    };
    // tunnel 行（pre-TLS raw CONNECT）：只有连接元数据——无 code/ttft/usage
    //（契约 §1.10 status="tunnel"；UI 仅在 code 缺失时按 TCP 隧道展示）。
    let is_tunnel = record.kind == FlowKind::Tunnel;
    let status = if is_tunnel {
        RequestStatus::Tunnel
    } else {
        status
    };
    RequestLog {
        // id 由 store push 时按序号编号（`req-<n>`）。
        id: String::new(),
        ts: crate::events::now_unix_ms(),
        end_at: Some(crate::events::now_unix_ms()),
        agent_id: None,
        agent_label: if record.app.is_empty() {
            "unknown".to_string()
        } else {
            record.app.clone()
        },
        launch_session_id: if record.session_id.is_empty() {
            None
        } else {
            Some(record.session_id.clone())
        },
        endpoint_id: if record.endpoint_id.is_empty() {
            None
        } else {
            Some(record.endpoint_id.clone())
        },
        host: record.host.clone(),
        path: record.path.clone(),
        method: if record.method.is_empty() {
            None
        } else {
            Some(record.method.clone())
        },
        original_model: non_empty(record.original_model.clone()),
        actual_model: non_empty(record.actual_model.clone()),
        provider: record.provider.clone(),
        strategy,
        rule_id: non_empty(record.selected_rule_id.clone()),
        rule_name: non_empty(record.rule_name.clone()),
        trace: record.trace.clone(),
        status,
        code: if is_tunnel || record.status == 0 {
            None
        } else {
            Some(record.status)
        },
        latency: Some(record.duration_ms as f64),
        ttft: if is_tunnel {
            None
        } else {
            record.ttft_ms.map(|v| v as f64)
        },
        // usage（含 quality）来自 gateway 对真实 upstream 响应的解析；缺失时
        // 如实缺席，不做本地估算编造。
        usage: if is_tunnel {
            None
        } else {
            record.usage.clone()
        },
        bytes: Some(record.bytes_to_client + record.bytes_to_upstream),
        error,
        fallback: record.fallback.clone(),
        request_modified: record.request_modified,
        // 正文预览（storeBodies）：tunnel 行无 HTTP 语义，恒缺席。
        request_body: if is_tunnel {
            None
        } else {
            record.request_body.clone()
        },
        response_body: if is_tunnel {
            None
        } else {
            record.response_body.clone()
        },
    }
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::{FallbackInfo, TraceStep, Usage, UsageQuality};

    fn sample_record() -> FlowRecord {
        FlowRecord {
            connection_id: "conn-abc".into(),
            listener: "mitm",
            kind: qioqio_contract::FlowKind::Http,
            endpoint_id: "ep-anthropic".into(),
            adapter: "anthropic_messages".into(),
            decision: "route".into(),
            reason: "rule:demo".into(),
            selected_rule_id: "rule-demo".into(),
            rule_name: "Demo rule".into(),
            trace: vec![TraceStep {
                rule_id: "rule-demo".into(),
                name: "Demo rule".into(),
                matched: true,
                note: "matched: endpoint=ep-anthropic".into(),
            }],
            method: "POST".into(),
            host: "api.anthropic.com".into(),
            port: 443,
            path: "/v1/messages".into(),
            app: "claude".into(),
            session_id: String::new(),
            original_model: "claude-x".into(),
            actual_model: "mock-strong".into(),
            model_source: "rule".into(),
            provider: "mock".into(),
            fallback: Some(FallbackInfo {
                from: "a".into(),
                to: "b".into(),
                reason: "provider_unavailable".into(),
            }),
            request_modified: true,
            status: 200,
            streaming: true,
            ttft_ms: Some(120),
            first_event_ms: None,
            duration_ms: 900,
            bytes_to_upstream: 1024,
            bytes_to_client: 4096,
            usage: Some(Usage::counts(25, 17, 10, UsageQuality::Upstream)),
            outcome: FlowOutcome::Completed,
            detail: String::new(),
            request_body: None,
            response_body: None,
        }
    }

    #[test]
    fn conversion_maps_metadata_and_status() {
        let log = flow_to_request_log(&sample_record());
        assert_eq!(log.agent_label, "claude");
        assert_eq!(log.endpoint_id.as_deref(), Some("ep-anthropic"));
        assert_eq!(log.strategy, RequestStrategy::Route);
        assert_eq!(log.status, RequestStatus::Ok);
        assert_eq!(log.code, Some(200));
        assert_eq!(log.latency, Some(900.0));
        assert_eq!(log.ttft, Some(120.0));
        assert_eq!(log.bytes, Some(4096 + 1024));
        // 规则身份与评估轨迹随 FlowRecord 原样透传。
        assert_eq!(log.rule_id.as_deref(), Some("rule-demo"));
        assert_eq!(log.rule_name.as_deref(), Some("Demo rule"));
        assert_eq!(log.trace.len(), 1);
        assert_eq!(log.trace[0].rule_id, "rule-demo");
        assert!(log.trace[0].matched);
        assert!(log.error.is_none());
        assert!(log.fallback.is_some());
        // 空模型 → None（不是空串）。
        let mut empty_model = sample_record();
        empty_model.original_model = String::new();
        assert_eq!(flow_to_request_log(&empty_model).original_model, None);
    }

    #[test]
    fn missing_rule_identity_maps_to_none_and_empty_trace() {
        // 未命中任何规则（如真机 GET /v1/messages 经 MITM 的 passthrough）：
        // rule_id/rule_name 为空串 → None，trace 原样透传（含 endpoint-registry
        // 未命中步），/api/requests/{id}.trace 不再恒空但仍如实。
        let mut record = sample_record();
        record.decision = "passthrough".into();
        record.selected_rule_id = String::new();
        record.rule_name = String::new();
        record.trace = vec![TraceStep {
            rule_id: "endpoint-registry".into(),
            name: "Endpoint registry".into(),
            matched: false,
            note: "no enabled endpoint route for api.anthropic.com".into(),
        }];
        let log = flow_to_request_log(&record);
        assert_eq!(log.strategy, RequestStrategy::Passthrough);
        assert_eq!(
            log.rule_id, None,
            "空串规则 id → None（与 endpoint_id 同法）"
        );
        assert_eq!(log.rule_name, None);
        assert_eq!(log.trace.len(), 1);
        assert_eq!(log.trace[0].rule_id, "endpoint-registry");
        assert!(!log.trace[0].matched);
        // 序列化不含任何正文/凭据通道（metadata-only 边界不回归）。
        let json = serde_json::to_string(&log).unwrap();
        for banned in ["prompt", "authorization", "cookie", "apiKey", "\"body\""] {
            assert!(
                !json
                    .to_ascii_lowercase()
                    .contains(&banned.to_ascii_lowercase()),
                "request log must never carry {banned}: {json}"
            );
        }
    }

    #[test]
    fn tunnel_record_maps_to_tunnel_row_without_code_ttft_usage() {
        let tunnel = FlowRecord {
            connection_id: "conn-t".into(),
            listener: "frontend",
            kind: qioqio_contract::FlowKind::Tunnel,
            decision: "passthrough".into(),
            reason: "unknown_endpoint".into(),
            method: "CONNECT".into(),
            host: "open.bigmodel.cn".into(),
            port: 443,
            path: String::new(),
            app: "claude".into(),
            status: 200,
            duration_ms: 1500,
            bytes_to_upstream: 320,
            bytes_to_client: 1024,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        };
        let log = flow_to_request_log(&tunnel);
        assert_eq!(log.status, RequestStatus::Tunnel);
        assert_eq!(log.strategy, RequestStrategy::Passthrough);
        assert_eq!(log.method.as_deref(), Some("CONNECT"));
        assert_eq!(log.code, None, "tunnel 行无 HTTP code");
        assert_eq!(log.ttft, None);
        assert_eq!(log.usage, None);
        assert_eq!(log.path, "");
        assert_eq!(log.agent_label, "claude");
        assert_eq!(log.bytes, Some(320 + 1024));
        assert!(log.error.is_none());
        // bypass 决策同样映射（决策词 → strategy）。
        let mut bypass = tunnel.clone();
        bypass.decision = "bypass".into();
        assert_eq!(
            flow_to_request_log(&bypass).strategy,
            RequestStrategy::Bypass
        );
    }

    #[test]
    fn usage_skips_tunnel_rows() {
        let store = std::sync::Arc::new(RequestStore::new());
        let bus = std::sync::Arc::new(crate::events::EventBus::default());
        let bridge = FlowBridge::new(std::sync::Arc::clone(&store), bus);
        bridge.record(sample_record());
        let tunnel = FlowRecord {
            connection_id: "conn-t".into(),
            listener: "frontend",
            kind: qioqio_contract::FlowKind::Tunnel,
            decision: "passthrough".into(),
            method: "CONNECT".into(),
            host: "open.bigmodel.cn".into(),
            port: 443,
            status: 200,
            duration_ms: 100,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        };
        bridge.record(tunnel);
        let buckets = store.usage(None, None, UsageGroupBy::Model);
        // 隧道行不产生桶，也不增加 requests 计数。
        assert_eq!(buckets.len(), 1, "tunnel row must not create a bucket");
        let total: u64 = buckets.iter().map(|b| b.requests).sum();
        assert_eq!(total, 1, "tunnel row must not be counted as a request");
        assert_eq!(store.len(), 2, "tunnel row itself is still stored");
    }

    #[test]
    fn store_query_filters_and_pagination() {
        let store = std::sync::Arc::new(RequestStore::new());
        let bus = std::sync::Arc::new(crate::events::EventBus::default());
        let bridge = FlowBridge::new(std::sync::Arc::clone(&store), bus);
        for i in 0..5 {
            let mut record = sample_record();
            record.detail = String::new();
            record.host = format!("host-{i}.example.com");
            bridge.record(record);
        }
        assert_eq!(store.len(), 5);
        let (page, next) = store.query(2, None, None, None, None, false, None);
        assert_eq!(page.len(), 2);
        assert!(next.is_some(), "有更旧记录时给出 next_since_id");
        let oldest_in_page = next.as_deref().unwrap();
        let (older, next2) = store.query(2, Some(oldest_in_page), None, None, None, false, None);
        assert_eq!(older.len(), 2);
        assert!(older[0].ts <= page[1].ts || older[0].id < page[1].id);
        assert!(next2.is_some());
        // q 过滤。
        let (hits, _) = store.query(10, None, None, None, None, false, Some("host-3"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].host, "host-3.example.com");
        // 单条。
        let by_id = store.get(&page[0].id).unwrap();
        assert_eq!(by_id.id, page[0].id);
        assert!(store.get("req-99999").is_none());
    }

    #[test]
    fn usage_aggregates_by_model() {
        let store = std::sync::Arc::new(RequestStore::new());
        let bus = std::sync::Arc::new(crate::events::EventBus::default());
        let bridge = FlowBridge::new(std::sync::Arc::clone(&store), bus);
        bridge.record(sample_record());
        let mut failed = sample_record();
        failed.outcome = FlowOutcome::UpstreamError;
        failed.actual_model = String::new();
        bridge.record(failed);
        let buckets = store.usage(None, None, UsageGroupBy::Model);
        assert_eq!(buckets.len(), 2, "空 actual_model 落 unknown 桶");
        let total: u64 = buckets.iter().map(|b| b.requests).sum();
        assert_eq!(total, 2);
        let errors: u64 = buckets.iter().map(|b| b.errors).sum();
        assert_eq!(errors, 1);
        // 两条记录各带 usage input_tokens=25。
        let tokens_in: u64 = buckets.iter().map(|b| b.tokens_in).sum();
        assert_eq!(tokens_in, 50);
    }
}
