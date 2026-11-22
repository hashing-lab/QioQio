//! RequestLog 存储 + usage 聚合（daemon `/api/requests`、`/api/usage`）。
//!
//! 数据来源：gateway MITM 的 metadata-only [`FlowRecord`]（经 `FlowSink`
//! 注入）。转换处只映射元数据；`trace` 本阶段如实为空（gateway 侧 FlowRecord
//! 未携带 trace，stage-7 阶段接 PolicyPlane 返回值后补齐——KNOWN-LIMITATIONS
//! 有对应条目）。绝不记录 prompt/Authorization/Cookie/token/body。

use std::collections::VecDeque;
use std::sync::Mutex;

use qioqio_contract::{RequestLog, RequestStatus, RequestStrategy, UsageGroupBy};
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
        rule_id: None,
        rule_name: None,
        trace: Vec::new(),
        status,
        code: if record.status == 0 {
            None
        } else {
            Some(record.status)
        },
        latency: Some(record.duration_ms as f64),
        ttft: record.ttft_ms.map(|v| v as f64),
        // usage（含 quality）来自 gateway 对真实 upstream 响应的解析；缺失时
        // 如实缺席，不做本地估算编造。
        usage: record.usage.clone(),
        bytes: Some(record.bytes_to_client + record.bytes_to_upstream),
        error,
        fallback: record.fallback.clone(),
        request_modified: record.request_modified,
    }
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_contract::{FallbackInfo, Usage, UsageQuality};

    fn sample_record() -> FlowRecord {
        FlowRecord {
            connection_id: "conn-abc".into(),
            listener: "mitm",
            endpoint_id: "ep-anthropic".into(),
            adapter: "anthropic_messages".into(),
            decision: "route".into(),
            reason: "rule:demo".into(),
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
        assert!(log.trace.is_empty(), "trace 本阶段如实为空");
        assert!(log.error.is_none());
        assert!(log.fallback.is_some());
        // 空模型 → None（不是空串）。
        let mut empty_model = sample_record();
        empty_model.original_model = String::new();
        assert_eq!(flow_to_request_log(&empty_model).original_model, None);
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
