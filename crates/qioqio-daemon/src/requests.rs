//! RequestLog 存储 + usage 聚合（daemon `/api/requests`、`/api/usage`）。
//!
//! 数据来源：gateway 的 [`FlowRecord`]（经 `FlowSink` 注入）。转换处映射
//! 元数据 + 正文（storeBodies/devMode）；`trace`/规则身份随 FlowRecord 原样
//! 透传（PolicyEvaluator 输出，note 只含 host/rule/app/model 元数据）。
//! 开发模式（devMode）下 FlowRecord.dev 存在 → `RequestLog.dev` 补齐被
//! 默认映射省略的字段（reason/detail/modelSource/adapter/connectionId/
//! listener/streaming/firstEventMs/收发字节分项 + query/三组头部/上游 URL）。
//!
//! 列表（`GET /api/requests`）只给元数据（[`RequestLog::without_payload`]），
//! 正文与 `dev` 只在详情（`GET /api/requests/{id}`）——开发模式正文不截断，
//! 列表带全文会随行数线性膨胀。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use qioqio_contract::{
    BodyStorageMeta, FlowKind, RequestLog, RequestLogDev, RequestStatus, RequestStrategy,
    RequestTimelineEvent, SessionDetail, SessionKeySource, SessionSummary, SessionsPage,
    StorageClearResult, StorageStats, UsageBucket, UsageCoverageSummary, UsageGroupBy, UsageReport,
};
use qioqio_gateway::flow::{FlowOutcome, FlowRecord, FlowSink};

use crate::models::ModelCatalogStore;
use crate::paths::Paths;
use crate::storage::{DiskLogStore, RecordBodyFlags};

/// 内存模式 ring 容量。
pub const REQUEST_RING_CAPACITY: usize = 2048;
/// 内存热缓存正文字节上限（64 MiB；超限优先释放最旧内存正文，防止 devMode OOM）。
pub const HOT_BODY_MEMORY_CAP_BYTES: usize = 64 * 1024 * 1024;
const WRITER_QUEUE_CAPACITY: usize = 256;

#[derive(Debug, Default)]
struct StoreState {
    seq: u64,
    items: VecDeque<(u64, RequestLog)>,
    hot_body_bytes: usize,
    pending: VecDeque<(u64, RequestLog)>,
}

enum WriteCmd {
    Record {
        seq: u64,
        log: Box<RequestLog>,
        flags: RecordBodyFlags,
    },
    Flush(std::sync::mpsc::Sender<()>),
}

struct DiskBackend {
    disk: Arc<Mutex<DiskLogStore>>,
    tx: SyncSender<WriteCmd>,
    _worker: std::thread::JoinHandle<()>,
}

impl std::fmt::Debug for DiskBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskBackend").finish_non_exhaustive()
    }
}

/// 请求记录存储（支持纯内存测试模式与后台异步落盘+5 GiB 配额模式）。
#[derive(Debug)]
pub struct RequestStore {
    state: Arc<Mutex<StoreState>>,
    disk: Option<DiskBackend>,
}

impl Default for RequestStore {
    fn default() -> Self {
        Self::new()
    }
}

impl RequestStore {
    /// 构造纯内存模式（有界 2048 条 + 64 MiB 热正文内存护栏）。
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(StoreState::default())),
            disk: None,
        }
    }

    /// 构造带持久化磁盘存储与配额治理的 store（daemon 生产/集成路径）。
    #[must_use]
    pub fn with_disk(paths: &Paths, limit_mb: u32, retention_days: u32) -> Self {
        match DiskLogStore::open(
            paths.store_dir(),
            paths.logs_dir().to_path_buf(),
            limit_mb,
            retention_days,
        ) {
            Ok(disk) => Self::with_disk_store(disk),
            Err(_) => Self::new(),
        }
    }

    /// 以已有 [`DiskLogStore`] 构造（供精准配额/重启测试注入）。
    #[must_use]
    pub fn with_disk_store(disk: DiskLogStore) -> Self {
        let initial_seq = disk.next_seq().saturating_sub(1);
        let state = Arc::new(Mutex::new(StoreState {
            seq: initial_seq,
            ..StoreState::default()
        }));
        let disk = Arc::new(Mutex::new(disk));
        let (tx, rx) = std::sync::mpsc::sync_channel::<WriteCmd>(WRITER_QUEUE_CAPACITY);
        let worker_disk = Arc::clone(&disk);
        let worker_state = Arc::clone(&state);
        let worker = std::thread::Builder::new()
            .name("qioqio-log-writer".to_string())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        WriteCmd::Record { seq, log, flags } => {
                            {
                                let mut d = worker_disk
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                d.store_record(seq, *log, flags);
                            }
                            let mut st = worker_state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if let Some(pos) = st.pending.iter().position(|(s, _)| *s == seq) {
                                st.pending.remove(pos);
                            }
                        }
                        WriteCmd::Flush(ack) => {
                            let _ = ack.send(());
                        }
                    }
                }
            })
            .expect("spawn log writer thread");
        Self {
            state,
            disk: Some(DiskBackend {
                disk,
                tx,
                _worker: worker,
            }),
        }
    }

    fn push_with_flags(&self, mut record: RequestLog, flags: RecordBodyFlags) -> u64 {
        let seq = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.seq += 1;
            let seq = guard.seq;
            record.id = format!("req-{seq}");
            if self.disk.is_some() {
                // 磁盘模式：进 pending，等待后台落盘后移除；保证写后立即可查。
                if guard.pending.len() >= WRITER_QUEUE_CAPACITY {
                    guard.pending.pop_front();
                }
                guard.pending.push_back((seq, record.clone()));
            } else {
                // 纯内存模式：条数上限 2048 + 热正文内存护栏 64 MiB。
                let added_bytes = payload_mem_bytes(&record);
                guard.hot_body_bytes = guard.hot_body_bytes.saturating_add(added_bytes);
                if guard.items.len() >= REQUEST_RING_CAPACITY
                    && let Some((_, removed)) = guard.items.pop_front()
                {
                    guard.hot_body_bytes = guard
                        .hot_body_bytes
                        .saturating_sub(payload_mem_bytes(&removed));
                }
                guard.items.push_back((seq, record.clone()));
                // 若热正文内存超过 64 MiB，从最旧条目开始剥离内存正文（保留元数据）。
                for idx in 0..guard.items.len().saturating_sub(1) {
                    if guard.hot_body_bytes <= HOT_BODY_MEMORY_CAP_BYTES {
                        break;
                    }
                    let item = &mut guard.items[idx].1;
                    let sz = payload_mem_bytes(item);
                    if sz > 0 {
                        *item = item.clone().without_payload();
                        guard.hot_body_bytes = guard.hot_body_bytes.saturating_sub(sz);
                    }
                }
            }
            seq
        };

        if let Some(backend) = &self.disk {
            let cmd = WriteCmd::Record {
                seq,
                log: Box::new(record),
                flags,
            };
            match backend.tx.try_send(cmd) {
                Ok(()) => {}
                Err(TrySendError::Full(WriteCmd::Record { seq, log, flags })) => {
                    // 队列饱和降级：放弃正文持久化、仅尝试阻塞写入元数据或留存元数据，绝不阻塞网关。
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(pos) = st.pending.iter().position(|(s, _)| *s == seq) {
                        st.pending.remove(pos);
                    }
                    drop(st);
                    let meta_only = (*log).without_payload();
                    let _ = backend.tx.try_send(WriteCmd::Record {
                        seq,
                        log: Box::new(meta_only),
                        flags: RecordBodyFlags {
                            request_content_type: flags.request_content_type,
                            response_content_type: flags.response_content_type,
                            request_truncated: flags.request_truncated,
                            response_truncated: flags.response_truncated,
                            request_binary_omitted: true,
                            response_binary_omitted: true,
                            bytes_to_upstream: flags.bytes_to_upstream,
                            bytes_to_client: flags.bytes_to_client,
                        },
                    });
                }
                Err(TrySendError::Full(WriteCmd::Flush(_)) | TrySendError::Disconnected(_)) => {}
            }
        }
        seq
    }

    /// 阻塞等待后台落盘队列全部写完（停机收尾与确定性测试用）。
    pub fn flush(&self) {
        let Some(backend) = &self.disk else {
            return;
        };
        let (ack_tx, ack_rx) = std::sync::mpsc::channel();
        if backend.tx.send(WriteCmd::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }
}

/// `GET /api/requests` 完整过滤与排序条件（Stage 09）。
#[derive(Debug, Clone, Default)]
pub struct RequestFilter {
    pub limit: u32,
    pub since_id: Option<String>,
    pub agent_id: Option<String>,
    pub endpoint_id: Option<String>,
    pub status: Option<RequestStatus>,
    pub modified_only: bool,
    pub model_only: bool,
    pub exclude_passthrough: bool,
    pub q: Option<String>,
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub protocol: Option<String>,
    pub sort: Option<String>,
}

impl RequestStore {
    pub(crate) fn collect_all_metadata(&self) -> Vec<(u64, RequestLog)> {
        if let Some(backend) = &self.disk {
            let disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let disk_max_seq = disk
                .iter_metadata()
                .next_back()
                .map(|(s, _)| s)
                .unwrap_or(0);
            let mut out: Vec<(u64, RequestLog)> = disk
                .iter_metadata()
                .map(|(s, log)| (s, log.clone()))
                .collect();
            for (seq, log) in &state.pending {
                if *seq > disk_max_seq {
                    out.push((*seq, log.clone()));
                }
            }
            return out;
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.items.iter().cloned().collect()
    }

    /// 按 Stage 09 扩展过滤/排序分页查询请求元数据；返回 `(page_items, next_since_id, total_matched)`。
    #[must_use]
    pub fn query_filtered(&self, filter: &RequestFilter) -> (Vec<RequestLog>, Option<String>, u64) {
        let take = usize::try_from(filter.limit.max(1)).unwrap_or(50).min(500);
        let needle = filter
            .q
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let sort_key = filter.sort.as_deref().unwrap_or("ts_desc");

        let all = self.collect_all_metadata();
        let mut matched: Vec<(u64, RequestLog)> = all
            .into_iter()
            .filter(|(_, log)| matches_filter(log, filter, needle.as_deref()))
            .collect();

        let total_matched = matched.len() as u64;
        match sort_key {
            "ts_asc" => {
                matched.sort_by(|(sa, a), (sb, b)| a.ts.cmp(&b.ts).then_with(|| sa.cmp(sb)))
            }
            "latency_desc" => matched.sort_by(|(sa, a), (sb, b)| {
                b.latency
                    .unwrap_or(-1.0)
                    .total_cmp(&a.latency.unwrap_or(-1.0))
                    .then_with(|| sb.cmp(sa))
            }),
            "tokens_desc" => matched.sort_by(|(sa, a), (sb, b)| {
                let ta = a.usage.as_ref().map_or(0, |u| u.tokens_in + u.tokens_out);
                let tb = b.usage.as_ref().map_or(0, |u| u.tokens_in + u.tokens_out);
                tb.cmp(&ta).then_with(|| sb.cmp(sa))
            }),
            // 默认按最新序号倒序（与历史 sinceId < seq 语义严格兼容）。
            _ => matched.sort_by(|(sa, _), (sb, _)| sb.cmp(sa)),
        }

        let start_idx = if let Some(since_id) = filter.since_id.as_deref() {
            if matches!(sort_key, "ts_desc" | "") {
                if let Some(floor) = parse_request_id(since_id) {
                    matched
                        .iter()
                        .position(|(seq, _)| *seq < floor)
                        .unwrap_or(matched.len())
                } else {
                    0
                }
            } else if let Some(pos) = matched.iter().position(|(_, log)| log.id == since_id) {
                pos + 1
            } else {
                0
            }
        } else {
            0
        };

        let slice = &matched[start_idx..];
        let has_more = slice.len() > take;
        let page: Vec<RequestLog> = slice
            .iter()
            .take(take)
            .map(|(_, log)| log.clone())
            .collect();
        let next_since_id = if has_more {
            page.last().map(|log| log.id.clone())
        } else {
            None
        };
        (page, next_since_id, total_matched)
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
        model_only: bool,
        q: Option<&str>,
    ) -> (Vec<RequestLog>, Option<String>) {
        let filter = RequestFilter {
            limit,
            since_id: since_id.map(ToOwned::to_owned),
            agent_id: agent_id.map(ToOwned::to_owned),
            endpoint_id: endpoint_id.map(ToOwned::to_owned),
            status,
            modified_only,
            model_only,
            q: q.map(ToOwned::to_owned),
            ..RequestFilter::default()
        };
        let (rows, next_since_id, _) = self.query_filtered(&filter);
        (rows, next_since_id)
    }

    /// 按 id 取单条（`GET /api/requests/{id}`）。
    #[must_use]
    pub fn get(&self, id: &str) -> Option<RequestLog> {
        let want = parse_request_id(id)?;
        if let Some(backend) = &self.disk {
            let in_pending = {
                let guard = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.pending.iter().any(|(seq, _)| *seq == want)
            };
            if in_pending {
                self.flush();
            }
            let disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return disk.hydrate_detail(want);
        }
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

    /// 统计过去 24 小时每条规则的真实命中次数与最近命中时间戳（UNIX ms）。
    #[must_use]
    pub fn rule_hit_stats_24h(&self, now_ms: u64) -> BTreeMap<String, (u64, f64)> {
        let cutoff = now_ms.saturating_sub(86_400_000);
        let mut stats: BTreeMap<String, (u64, f64)> = BTreeMap::new();
        for (_, log) in self.collect_all_metadata() {
            let Some(ref rule_id) = log.rule_id else {
                continue;
            };
            if log.ts < cutoff {
                continue;
            }
            let ts_f = log.ts as f64;
            let entry = stats.entry(rule_id.clone()).or_insert((0, 0.0));
            entry.0 = entry.0.saturating_add(1);
            if ts_f > entry.1 {
                entry.1 = ts_f;
            }
        }
        stats
    }

    /// usage 聚合（`GET /api/usage`；from/to 为 unix ms 含端点）。
    #[must_use]
    pub fn usage(
        &self,
        from: Option<u64>,
        to: Option<u64>,
        group_by: UsageGroupBy,
    ) -> Vec<UsageBucketAcc> {
        let mut buckets: BTreeMap<String, UsageBucketAcc> = BTreeMap::new();
        let hourly = match (from, to) {
            (Some(f), Some(t)) => t.saturating_sub(f) <= 48 * 3_600_000,
            _ => false,
        };
        for (_, log) in self.collect_all_metadata() {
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
            let key = group_key(&log, group_by, hourly);
            let entry = buckets.entry(key.clone()).or_default();
            if entry.key.is_empty() {
                entry.key = key;
            }
            entry.tokens_in += log.usage.as_ref().map_or(0, |u| u.tokens_in);
            entry.tokens_out += log.usage.as_ref().map_or(0, |u| u.tokens_out);
            entry.cached += log.usage.as_ref().map_or(0, |u| u.cached);
            entry.requests += 1;
            if log.status == RequestStatus::Error {
                entry.errors += 1;
            }
        }
        buckets.into_values().collect()
    }

    /// Stage 09：带诚实价格计算与覆盖度/缺失说明的用量汇总。
    #[must_use]
    pub fn usage_with_pricing(
        &self,
        from: Option<u64>,
        to: Option<u64>,
        group_by: UsageGroupBy,
        models: &ModelCatalogStore,
    ) -> UsageReport {
        #[derive(Default)]
        struct BucketState {
            key: String,
            tokens_in: u64,
            tokens_out: u64,
            cached: u64,
            requests: u64,
            errors: u64,
            cost_sum: f64,
            priced_requests: u64,
            unpriced_requests: u64,
            missing_usage_requests: u64,
        }

        let hourly = match (from, to) {
            (Some(f), Some(t)) => t.saturating_sub(f) <= 48 * 3_600_000,
            _ => false,
        };
        let mut buckets: BTreeMap<String, BucketState> = BTreeMap::new();
        let mut coverage = UsageCoverageSummary::default();

        for (_, log) in self.collect_all_metadata() {
            if let Some(f) = from
                && log.ts < f
            {
                continue;
            }
            if let Some(t) = to
                && log.ts > t
            {
                continue;
            }
            coverage.total_requests += 1;
            if log.status == RequestStatus::Tunnel || log.strategy == RequestStrategy::Passthrough {
                coverage.unparsed_or_passthrough_requests += 1;
                continue;
            }

            let key = group_key(&log, group_by, hourly);
            let bucket = buckets.entry(key.clone()).or_default();
            if bucket.key.is_empty() {
                bucket.key = key;
            }
            bucket.requests += 1;
            if log.status == RequestStatus::Error {
                bucket.errors += 1;
            }
            if let Some(u) = &log.usage {
                coverage.observed_usage_requests += 1;
                bucket.tokens_in += u.tokens_in;
                bucket.tokens_out += u.tokens_out;
                bucket.cached += u.cached;
            } else {
                coverage.missing_usage_requests += 1;
                bucket.missing_usage_requests += 1;
            }
            if let Some(cost) = compute_request_cost(&log, models) {
                coverage.priced_requests += 1;
                bucket.priced_requests += 1;
                bucket.cost_sum += cost;
            } else {
                coverage.unpriced_requests += 1;
                bucket.unpriced_requests += 1;
            }
        }

        coverage.note = format!(
            "总计 {} 条请求：已观测 Token 用量 {} 条，未上报用量 {} 条，未解密透传跳过 {} 条；可核算费用 {} 条，缺少真实单价记为 Unknown {} 条。",
            coverage.total_requests,
            coverage.observed_usage_requests,
            coverage.missing_usage_requests,
            coverage.unparsed_or_passthrough_requests,
            coverage.priced_requests,
            coverage.unpriced_requests,
        );

        let out_buckets = buckets
            .into_values()
            .map(|b| UsageBucket {
                key: b.key,
                tokens_in: b.tokens_in,
                tokens_out: b.tokens_out,
                cached: b.cached,
                requests: b.requests,
                errors: b.errors,
                cost_estimate: if b.priced_requests > 0 {
                    Some(b.cost_sum)
                } else {
                    None
                },
                priced_requests: b.priced_requests,
                unpriced_requests: b.unpriced_requests,
                missing_usage_requests: b.missing_usage_requests,
            })
            .collect();

        UsageReport {
            buckets: out_buckets,
            coverage: Some(coverage),
        }
    }

    /// Stage 09：列出可追溯会话聚合列表（按最后活跃时间倒序）。
    #[must_use]
    pub fn list_sessions(
        &self,
        from: Option<u64>,
        to: Option<u64>,
        agent_id: Option<&str>,
        q: Option<&str>,
        limit: u32,
        models: &ModelCatalogStore,
    ) -> SessionsPage {
        #[derive(Default)]
        struct Acc {
            session_id: String,
            session_source: String,
            session_source_note: Option<String>,
            agent_id: Option<String>,
            agent_label: String,
            providers: BTreeSet<String>,
            models: BTreeSet<String>,
            request_count: u64,
            error_count: u64,
            tokens_in: u64,
            tokens_out: u64,
            cached: u64,
            cost_sum: f64,
            priced_requests: u64,
            unpriced_requests: u64,
            started_at: u64,
            last_activity_at: u64,
        }

        let needle = q
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut by_session: BTreeMap<String, Acc> = BTreeMap::new();

        for (_, log) in self.collect_all_metadata() {
            if let Some(f) = from
                && log.ts < f
            {
                continue;
            }
            if let Some(t) = to
                && log.ts > t
            {
                continue;
            }
            if log.status == RequestStatus::Tunnel {
                continue;
            }
            if let Some(aid) = agent_id
                && !matches_agent_filter(&log, aid)
            {
                continue;
            }
            let (sid, src, note) = resolve_session_identity(&log);
            let acc = by_session.entry(sid.clone()).or_default();
            if acc.session_id.is_empty() {
                acc.session_id = sid;
                acc.session_source = src;
                acc.session_source_note = note;
                acc.agent_id = log.agent_id.clone();
                acc.agent_label = effective_agent_display(&log);
                acc.started_at = log.ts;
                acc.last_activity_at = log.ts;
            } else {
                acc.started_at = acc.started_at.min(log.ts);
                acc.last_activity_at = acc.last_activity_at.max(log.end_at.unwrap_or(log.ts));
                if acc.agent_id.is_none() && log.agent_id.is_some() {
                    acc.agent_id = log.agent_id.clone();
                }
            }
            if !log.provider.is_empty() {
                acc.providers.insert(log.provider.clone());
            }
            if let Some(m) = log
                .actual_model
                .as_deref()
                .or(log.original_model.as_deref())
                && !m.is_empty()
            {
                acc.models.insert(m.to_string());
            }
            acc.request_count += 1;
            if log.status == RequestStatus::Error {
                acc.error_count += 1;
            }
            if let Some(u) = &log.usage {
                acc.tokens_in += u.tokens_in;
                acc.tokens_out += u.tokens_out;
                acc.cached += u.cached;
            }
            if let Some(c) = compute_request_cost(&log, models) {
                acc.priced_requests += 1;
                acc.cost_sum += c;
            } else {
                acc.unpriced_requests += 1;
            }
        }

        let mut sessions: Vec<SessionSummary> = by_session
            .into_values()
            .map(|a| SessionSummary {
                session_id: a.session_id,
                session_source: a.session_source,
                session_source_note: a.session_source_note,
                agent_id: a.agent_id,
                agent_label: a.agent_label,
                providers: a.providers.into_iter().collect(),
                models: a.models.into_iter().collect(),
                request_count: a.request_count,
                error_count: a.error_count,
                tokens_in: a.tokens_in,
                tokens_out: a.tokens_out,
                cached: a.cached,
                cost_estimate: if a.priced_requests > 0 {
                    Some(a.cost_sum)
                } else {
                    None
                },
                unpriced_requests: a.unpriced_requests,
                started_at: a.started_at,
                last_activity_at: a.last_activity_at,
            })
            .filter(|s| {
                let Some(needle) = needle.as_deref() else {
                    return true;
                };
                format!(
                    "{} {} {} {} {}",
                    s.session_id,
                    s.session_source,
                    s.agent_label,
                    s.providers.join(" "),
                    s.models.join(" ")
                )
                .to_ascii_lowercase()
                .contains(needle)
            })
            .collect();

        sessions.sort_by(|a, b| {
            b.last_activity_at
                .cmp(&a.last_activity_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        let total = sessions.len() as u64;
        let take = usize::try_from(limit.max(1)).unwrap_or(50).min(500);
        sessions.truncate(take);
        SessionsPage { sessions, total }
    }

    /// Stage 09：读取单个会话关联的完整元数据请求时间线（按时间正序，剥离正文）。
    #[must_use]
    pub fn get_session(
        &self,
        session_id: &str,
        models: &ModelCatalogStore,
    ) -> Option<SessionDetail> {
        let mut matched: Vec<(u64, RequestLog, String, Option<String>)> = self
            .collect_all_metadata()
            .into_iter()
            .filter_map(|(seq, mut log)| {
                if log.status == RequestStatus::Tunnel {
                    return None;
                }
                let (sid, src, note) = resolve_session_identity(&log);
                if sid != session_id {
                    return None;
                }
                enrich_request_log(&mut log, models);
                Some((seq, log.without_payload(), src, note))
            })
            .collect();

        if matched.is_empty() {
            return None;
        }
        matched.sort_by(|a, b| a.1.ts.cmp(&b.1.ts).then_with(|| a.0.cmp(&b.0)));

        let mut providers = BTreeSet::new();
        let mut model_names = BTreeSet::new();
        let mut error_count = 0u64;
        let mut tokens_in = 0u64;
        let mut tokens_out = 0u64;
        let mut cached = 0u64;
        let mut cost_sum = 0.0f64;
        let mut priced_requests = 0u64;
        let mut unpriced_requests = 0u64;
        let mut started_at = u64::MAX;
        let mut last_activity_at = 0u64;
        let mut session_source = String::new();
        let mut session_source_note = None;
        let mut agent_id = None;
        let mut agent_label = "unknown".to_string();

        for (_, log, src, note) in &matched {
            if session_source.is_empty() {
                session_source = src.clone();
                session_source_note = note.clone();
                agent_id = log.agent_id.clone();
                agent_label = effective_agent_display(log);
            }
            if !log.provider.is_empty() {
                providers.insert(log.provider.clone());
            }
            if let Some(m) = log
                .actual_model
                .as_deref()
                .or(log.original_model.as_deref())
                && !m.is_empty()
            {
                model_names.insert(m.to_string());
            }
            if log.status == RequestStatus::Error {
                error_count += 1;
            }
            if let Some(u) = &log.usage {
                tokens_in += u.tokens_in;
                tokens_out += u.tokens_out;
                cached += u.cached;
            }
            if let Some(c) = log.cost_estimate {
                priced_requests += 1;
                cost_sum += c;
            } else {
                unpriced_requests += 1;
            }
            started_at = started_at.min(log.ts);
            last_activity_at = last_activity_at.max(log.end_at.unwrap_or(log.ts));
        }

        let summary = SessionSummary {
            session_id: session_id.to_string(),
            session_source,
            session_source_note,
            agent_id,
            agent_label,
            providers: providers.into_iter().collect(),
            models: model_names.into_iter().collect(),
            request_count: matched.len() as u64,
            error_count,
            tokens_in,
            tokens_out,
            cached,
            cost_estimate: if priced_requests > 0 {
                Some(cost_sum)
            } else {
                None
            },
            unpriced_requests,
            started_at,
            last_activity_at,
        };
        let requests = matched.into_iter().map(|(_, log, _, _)| log).collect();
        Some(SessionDetail {
            session: summary,
            requests,
        })
    }

    /// 磁盘与内存存储统计（`GET /api/storage`）。
    #[must_use]
    pub fn storage_stats(&self) -> StorageStats {
        if let Some(backend) = &self.disk {
            self.flush();
            let disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return disk.stats();
        }
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let text_body_count = guard
            .items
            .iter()
            .filter(|(_, l)| l.request_body.is_some() || l.response_body.is_some())
            .count() as u64;
        StorageStats {
            limit_bytes: DiskLogStore::default_limit_bytes(),
            total_bytes: guard.hot_body_bytes as u64,
            meta_bytes: 0,
            text_bodies_bytes: guard.hot_body_bytes as u64,
            media_bytes: 0,
            events_bytes: 0,
            request_count: guard.items.len() as u64,
            text_body_count,
            media_count: 0,
            evicted_body_count: 0,
            evicted_media_count: 0,
        }
    }

    /// 仅清空剥离的媒体附件（保留全部文本请求/响应与元数据）。
    #[must_use]
    pub fn clear_media(&self) -> StorageClearResult {
        if let Some(backend) = &self.disk {
            self.flush();
            let mut disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return disk.clear_media();
        }
        StorageClearResult {
            freed_bytes: 0,
            cleared_items: 0,
            stats: self.storage_stats(),
        }
    }

    /// 清空全部正文与媒体附件（保留元数据与 usage）。
    #[must_use]
    pub fn clear_bodies(&self) -> StorageClearResult {
        if let Some(backend) = &self.disk {
            self.flush();
            let mut disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return disk.clear_bodies();
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let freed = guard.hot_body_bytes as u64;
        let mut cleared = 0u64;
        for (_, item) in &mut guard.items {
            if item.request_body.is_some() || item.response_body.is_some() || item.dev.is_some() {
                *item = item.clone().without_payload();
                cleared += 1;
            }
        }
        guard.hot_body_bytes = 0;
        drop(guard);
        StorageClearResult {
            freed_bytes: freed,
            cleared_items: cleared,
            stats: self.storage_stats(),
        }
    }

    /// 清空全部请求记录与正文存储。
    #[must_use]
    pub fn clear_all(&self) -> StorageClearResult {
        if let Some(backend) = &self.disk {
            self.flush();
            let mut disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return disk.clear_all();
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cleared = guard.items.len() as u64;
        let freed = guard.hot_body_bytes as u64;
        guard.items.clear();
        guard.hot_body_bytes = 0;
        drop(guard);
        StorageClearResult {
            freed_bytes: freed,
            cleared_items: cleared,
            stats: self.storage_stats(),
        }
    }

    /// 实时更新磁盘空间上限与保留天数（立即按 1/5 淘汰超出部分）。
    pub fn update_limits(&self, limit_mb: u32, retention_days: u32) {
        if let Some(backend) = &self.disk {
            self.flush();
            let mut disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            disk.update_limits(limit_mb, retention_days);
        }
    }

    /// 定期清理过期日志。
    pub fn expire_old(&self) -> usize {
        if let Some(backend) = &self.disk {
            self.flush();
            let mut disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return disk.expire_old();
        }
        0
    }

    /// 读取独立媒体附件（`GET /api/storage/media/{sha256}`）。
    #[must_use]
    pub fn read_media(&self, sha256: &str) -> Option<(String, Vec<u8>)> {
        let backend = self.disk.as_ref()?;
        self.flush();
        let disk = backend
            .disk
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        disk.read_media(sha256)
    }

    /// 记录条数。
    #[must_use]
    pub fn len(&self) -> usize {
        if let Some(backend) = &self.disk {
            let disk = backend
                .disk
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let disk_max_seq = disk
                .iter_metadata()
                .next_back()
                .map(|(s, _)| s)
                .unwrap_or(0);
            let pending_extra = state
                .pending
                .iter()
                .filter(|(s, _)| *s > disk_max_seq)
                .count();
            return disk.len() + pending_extra;
        }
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

fn payload_mem_bytes(log: &RequestLog) -> usize {
    let req = log.request_body.as_ref().map_or(0, String::len);
    let resp = log.response_body.as_ref().map_or(0, String::len);
    let dev = usize::from(log.dev.is_some()) * 1024;
    req + resp + dev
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

fn effective_agent_display(log: &RequestLog) -> String {
    if let Some(attr) = &log.application_attribution
        && !attr.app_name.is_empty()
        && attr.app_name != "unknown"
    {
        return attr.app_name.clone();
    }
    if log.agent_label.is_empty() {
        log.agent_id
            .clone()
            .unwrap_or_else(|| "unknown".to_string())
    } else {
        log.agent_label.clone()
    }
}

fn effective_protocol(log: &RequestLog) -> &str {
    if let Some(proto) = log.protocol.as_deref() {
        return proto;
    }
    if log.status == RequestStatus::Tunnel {
        return "tunnel";
    }
    if log
        .method
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("GET"))
        && log.path.contains("realtime")
    {
        return "ws";
    }
    if log.streaming == Some(true) || log.dev.as_ref().is_some_and(|d| d.streaming) {
        return "sse";
    }
    "http"
}

fn is_passthrough_request(log: &RequestLog) -> bool {
    log.strategy == RequestStrategy::Passthrough
        || log.status == RequestStatus::Tunnel
        || effective_protocol(log).eq_ignore_ascii_case("tunnel")
        || log
            .method
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("CONNECT"))
}

fn matches_filter(log: &RequestLog, filter: &RequestFilter, needle: Option<&str>) -> bool {
    if let Some(from) = filter.from
        && log.ts < from
    {
        return false;
    }
    if let Some(to) = filter.to
        && log.ts > to
    {
        return false;
    }
    if let Some(agent) = filter.agent_id.as_deref()
        && !matches_agent_filter(log, agent)
    {
        return false;
    }
    if let Some(endpoint) = filter.endpoint_id.as_deref()
        && log.endpoint_id.as_deref() != Some(endpoint)
    {
        return false;
    }
    if let Some(want) = filter.status
        && log.status != want
    {
        return false;
    }
    if filter.modified_only && !log.request_modified {
        return false;
    }
    if filter.model_only && !log.is_model_invocation() {
        return false;
    }
    if filter.exclude_passthrough && is_passthrough_request(log) {
        return false;
    }
    if let Some(provider) = filter.provider.as_deref()
        && log.provider != provider
    {
        return false;
    }
    if let Some(model) = filter.model.as_deref()
        && log.actual_model.as_deref() != Some(model)
        && log.original_model.as_deref() != Some(model)
    {
        return false;
    }
    if let Some(proto) = filter.protocol.as_deref()
        && !effective_protocol(log).eq_ignore_ascii_case(proto)
    {
        return false;
    }
    if let Some(needle) = needle {
        let haystack = format!(
            "{} {} {} {} {} {} {} {} {} {} {}",
            log.id,
            log.host,
            log.path,
            log.endpoint_id.as_deref().unwrap_or(""),
            log.agent_label,
            log.provider,
            log.original_model.as_deref().unwrap_or(""),
            log.actual_model.as_deref().unwrap_or(""),
            log.rule_name.as_deref().unwrap_or(""),
            log.error.as_deref().unwrap_or(""),
            log.session_id.as_deref().unwrap_or(""),
        )
        .to_ascii_lowercase();
        if !haystack.contains(needle) {
            return false;
        }
    }
    true
}

/// 根据真实价格表和真实观测 token 计算单条请求费用；任一缺失返回 `None`（UI 展示 Unknown）。
#[must_use]
pub fn compute_request_cost(log: &RequestLog, models: &ModelCatalogStore) -> Option<f64> {
    if log.status == RequestStatus::Tunnel || log.strategy == RequestStrategy::Passthrough {
        return None;
    }
    let usage = log.usage.as_ref()?;
    let model_id = log
        .actual_model
        .as_deref()
        .or(log.original_model.as_deref())
        .filter(|s| !s.is_empty())?;
    let (in_1m, out_1m, cache_1m) = models.lookup_price(&log.provider, model_id)?;
    let uncached_in = usage.tokens_in.saturating_sub(usage.cached) as f64;
    let cached_in = usage.cached as f64;
    let out_toks = usage.tokens_out as f64;
    let cost = (uncached_in * in_1m + cached_in * cache_1m.unwrap_or(in_1m) + out_toks * out_1m)
        / 1_000_000.0;
    Some(cost)
}

/// 为返回给 Control API 的 `RequestLog` 补充价格费用与可追溯会话来源（不伪造缺失数据）。
pub fn enrich_request_log(log: &mut RequestLog, models: &ModelCatalogStore) {
    if log.protocol.is_none() {
        log.protocol = Some(effective_protocol(log).to_string());
    }
    if log.cost_estimate.is_none() {
        log.cost_estimate = compute_request_cost(log, models);
    }
    if log.session_id.is_none() || log.session_source.is_none() {
        let (sid, src, _) = resolve_session_identity(log);
        log.session_id = Some(sid);
        log.session_source = Some(src);
    }
}

/// 解析请求所属的可追溯会话 ID 与来源（无法确定时清晰标注 `local_inferred`）。
#[must_use]
pub fn resolve_session_identity(log: &RequestLog) -> (String, String, Option<String>) {
    if let Some(affinity) = &log.affinity_info
        && affinity.session_key_source != SessionKeySource::None
    {
        let src = match affinity.session_key_source {
            SessionKeySource::ExplicitHeader => "explicit_header",
            SessionKeySource::ExplicitBody => "explicit_body",
            SessionKeySource::LaunchSession => "launch_session",
            SessionKeySource::LocalDerived | SessionKeySource::None => "local_inferred",
        };
        let sid = log
            .session_id
            .clone()
            .or_else(|| log.launch_session_id.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("affinity::{}", effective_agent_display(log)));
        return (
            sid,
            src.to_string(),
            affinity
                .session_key_limitation
                .clone()
                .or_else(|| Some("来自 Session Affinity 键归属".to_string())),
        );
    }
    if let Some(sid) = log.launch_session_id.as_deref().filter(|s| !s.is_empty()) {
        return (
            sid.to_string(),
            "launch_session".to_string(),
            Some("来自 QioQio Console Launch 受控启动会话".to_string()),
        );
    }
    if let (Some(sid), Some(src)) = (log.session_id.as_deref(), log.session_source.as_deref())
        && !sid.is_empty()
        && !src.is_empty()
    {
        let note = match src {
            "explicit_header" => "来自请求显式 Session Header",
            "protocol_session_id" => "来自协议层会话字段",
            "launch_session" => "来自 QioQio Console Launch 受控启动会话",
            _ => "无法从协议头或启动会话确定，已按本地规则推断",
        };
        return (sid.to_string(), src.to_string(), Some(note.to_string()));
    }
    let window = log.ts / 1_800_000;
    let agent = log
        .agent_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            log.application_attribution
                .as_ref()
                .map(|a| a.app_name.as_str())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(if log.agent_label.is_empty() {
            "unknown"
        } else {
            log.agent_label.as_str()
        });
    let model = log
        .actual_model
        .as_deref()
        .or(log.original_model.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    (
        format!("local-inferred::{agent}::{}::{model}::{window}", log.host),
        "local_inferred".to_string(),
        Some(
            "无法从协议头或启动会话确定，已按 Agent + Host + Model + 30 分钟时间窗口本地推断"
                .to_string(),
        ),
    )
}

fn format_utc_bucket(ts_ms: u64, hourly: bool) -> String {
    let secs = ts_ms / 1000;
    let z = (secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    if hourly {
        let hour = (secs % 86_400) / 3_600;
        format!("{year:04}-{m:02}-{d:02} {hour:02}:00")
    } else {
        format!("{year:04}-{m:02}-{d:02}")
    }
}

fn group_key(log: &RequestLog, group_by: UsageGroupBy, hourly: bool) -> String {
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
        UsageGroupBy::Time => format_utc_bucket(log.ts, hourly),
    }
}

fn parse_request_id(id: &str) -> Option<u64> {
    id.strip_prefix("req-")?.parse().ok()
}

/// FlowBridge 挂接 Agent 观测器（随每次 FlowRecord 同步更新活跃实例与未知进程发现）。
pub struct AgentFlowObserver {
    pub registry: std::sync::Arc<crate::agents::AgentRegistry>,
    pub process_info: std::sync::Arc<dyn qioqio_platform::process::ProcessInfo>,
}

/// FlowBridge：`FlowSink` → RequestStore（+ `request.completed` 事件 + 入站指纹归因融合 + Agent 观测）。
pub struct FlowBridge {
    store: std::sync::Arc<RequestStore>,
    bus: std::sync::Arc<crate::events::EventBus>,
    attribution: Option<std::sync::Arc<crate::attribution::FingerprintAttributionStore>>,
    agent_observer: Option<AgentFlowObserver>,
}

impl std::fmt::Debug for FlowBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlowBridge").finish_non_exhaustive()
    }
}

impl FlowBridge {
    /// 构造（无持久化归因融合存储，测试与历史调用兼容）。
    #[must_use]
    pub fn new(
        store: std::sync::Arc<RequestStore>,
        bus: std::sync::Arc<crate::events::EventBus>,
    ) -> Self {
        Self {
            store,
            bus,
            attribution: None,
            agent_observer: None,
        }
    }

    /// 构造并绑定共享 [`crate::attribution::FingerprintAttributionStore`]。
    #[must_use]
    pub fn with_attribution(
        store: std::sync::Arc<RequestStore>,
        bus: std::sync::Arc<crate::events::EventBus>,
        attribution: std::sync::Arc<crate::attribution::FingerprintAttributionStore>,
    ) -> Self {
        Self {
            store,
            bus,
            attribution: Some(attribution),
            agent_observer: None,
        }
    }

    /// 构造并同时绑定入站归因融合存储与 [`crate::agents::AgentRegistry`]。
    #[must_use]
    pub fn with_attribution_and_agents(
        store: std::sync::Arc<RequestStore>,
        bus: std::sync::Arc<crate::events::EventBus>,
        attribution: std::sync::Arc<crate::attribution::FingerprintAttributionStore>,
        registry: std::sync::Arc<crate::agents::AgentRegistry>,
        process_info: std::sync::Arc<dyn qioqio_platform::process::ProcessInfo>,
    ) -> Self {
        Self {
            store,
            bus,
            attribution: Some(attribution),
            agent_observer: Some(AgentFlowObserver {
                registry,
                process_info,
            }),
        }
    }

    /// 存储视图（Control API 查询用）。
    #[must_use]
    pub fn store(&self) -> &RequestStore {
        &self.store
    }
}

impl FlowSink for FlowBridge {
    fn record(&self, record: FlowRecord) {
        let flags = RecordBodyFlags {
            request_content_type: record.request_content_type.clone(),
            response_content_type: record.response_content_type.clone(),
            request_truncated: record.request_body_truncated,
            response_truncated: record.response_body_truncated,
            request_binary_omitted: record.request_binary_omitted,
            response_binary_omitted: record.response_binary_omitted,
            bytes_to_upstream: record.bytes_to_upstream,
            bytes_to_client: record.bytes_to_client,
        };
        let matched_agent_id = self.agent_observer.as_ref().and_then(|observer| {
            observer.registry.observe_flow(
                &record,
                &crate::agents::FlowObservationContext::default(),
                observer.process_info.as_ref(),
                crate::events::now_unix_ms() as f64,
                Some(&self.bus),
            )
        });
        let mut log = flow_to_request_log_with_attribution(&record, self.attribution.as_deref());
        if log.agent_id.is_none() {
            log.agent_id.clone_from(&matched_agent_id);
        }
        let seq = self.store.push_with_flags(log, flags);
        let mut summary = serde_json::json!({
            "requestId": format!("req-{seq}"),
            "endpointId": record.endpoint_id,
            "host": record.host,
            "provider": record.provider,
            "status": record.status,
        });
        if let Some(ref agent_id) = matched_agent_id
            && let Some(obj) = summary.as_object_mut()
        {
            obj.insert(
                "agentId".to_string(),
                serde_json::Value::String(agent_id.clone()),
            );
        }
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
    flow_to_request_log_with_attribution(record, None)
}

/// FlowRecord → contract RequestLog，并在存在共享归因融合存储时观测并融合入站指纹与本地强归因。
#[must_use]
pub fn flow_to_request_log_with_attribution(
    record: &FlowRecord,
    attribution: Option<&crate::attribution::FingerprintAttributionStore>,
) -> RequestLog {
    let now_ms = crate::events::now_unix_ms();
    let application_attribution =
        attribution.map(|store| store.observe_and_fuse(record, now_ms as f64));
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
    // 开发模式附加字段：gateway 采集存在才出现（默认模式 JSON 缺席）；
    // 隧道行无 HTTP 语义，恒缺席。
    let dev = if is_tunnel {
        None
    } else {
        record.dev.clone().map(|capture| RequestLogDev {
            reason: record.reason.clone(),
            detail: record.detail.clone(),
            model_source: record.model_source.clone(),
            adapter: record.adapter.clone(),
            connection_id: record.connection_id.clone(),
            listener: record.listener.to_string(),
            streaming: record.streaming,
            first_event_ms: record.first_event_ms,
            bytes_to_upstream: record.bytes_to_upstream,
            bytes_to_client: record.bytes_to_client,
            capture,
        })
    };
    let end_ms = crate::events::now_unix_ms();
    let start_ms = end_ms.saturating_sub(record.duration_ms);
    let protocol = if is_tunnel {
        "tunnel".to_string()
    } else if record.adapter.contains("ws")
        || (record.method.eq_ignore_ascii_case("GET") && record.path.contains("realtime"))
    {
        "ws".to_string()
    } else if record.streaming {
        "sse".to_string()
    } else {
        "http".to_string()
    };
    let error_category = classify_error_category(record);
    let (session_id, session_source) = if record.session_id.is_empty() {
        (None, None)
    } else {
        (
            Some(record.session_id.clone()),
            Some("launch_session".to_string()),
        )
    };
    let events = build_flow_events(record, is_tunnel, &protocol);

    RequestLog {
        // id 由 store push 时按序号编号（`req-<n>`）。
        id: String::new(),
        ts: start_ms,
        end_at: Some(end_ms),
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
        dev,
        request_body_meta: if is_tunnel {
            None
        } else if record.request_binary_omitted {
            Some(BodyStorageMeta {
                raw_bytes: record.bytes_to_upstream,
                stored_bytes: 0,
                content_type: record.request_content_type.clone(),
                truncated: false,
                evicted: false,
                binary_omitted: true,
            })
        } else {
            record.request_body.as_ref().map(|b| BodyStorageMeta {
                raw_bytes: b.len() as u64,
                stored_bytes: b.len() as u64,
                content_type: record.request_content_type.clone(),
                truncated: record.request_body_truncated,
                evicted: false,
                binary_omitted: false,
            })
        },
        response_body_meta: if is_tunnel {
            None
        } else if record.response_binary_omitted {
            Some(BodyStorageMeta {
                raw_bytes: record.bytes_to_client,
                stored_bytes: 0,
                content_type: record.response_content_type.clone(),
                truncated: false,
                evicted: false,
                binary_omitted: true,
            })
        } else {
            record.response_body.as_ref().map(|b| BodyStorageMeta {
                raw_bytes: b.len() as u64,
                stored_bytes: b.len() as u64,
                content_type: record.response_content_type.clone(),
                truncated: record.response_body_truncated,
                evicted: false,
                binary_omitted: false,
            })
        },
        media_refs: Vec::new(),
        babel_tele: if is_tunnel {
            None
        } else {
            record.babel_tele.clone()
        },
        ingress_tls: record.ingress_tls.clone(),
        egress_tls_profile: if is_tunnel {
            None
        } else {
            record.egress_tls_profile.clone()
        },
        application_attribution,
        affinity_info: None,
        retry_attempts: Vec::new(),
        middleware_trace: if is_tunnel {
            Vec::new()
        } else {
            record.middleware_trace.clone()
        },
        upstream_path: record.upstream_path.clone(),
        upstream_epoch: record.upstream_epoch,
        protocol: Some(protocol),
        streaming: if is_tunnel {
            None
        } else {
            Some(record.streaming)
        },
        error_category,
        cost_estimate: None,
        session_id,
        session_source,
        routing_explanation: None,
        events,
    }
}

fn classify_error_category(record: &FlowRecord) -> Option<String> {
    if record.outcome == FlowOutcome::Completed && (record.status == 0 || record.status < 400) {
        return None;
    }
    let reason_l = record.reason.to_ascii_lowercase();
    let detail_l = record.detail.to_ascii_lowercase();
    let cat = match record.outcome {
        FlowOutcome::ClientCancelled => "client_cancelled",
        FlowOutcome::Rejected => "policy_rejected",
        FlowOutcome::UpstreamError | FlowOutcome::Completed => match record.status {
            401 | 403 => "auth_failed",
            429 => "rate_limited",
            400..=499 => "upstream_http_4xx",
            500..=599 => "upstream_http_5xx",
            _ if reason_l.contains("timeout") || detail_l.contains("timeout") => "timeout",
            _ if reason_l.contains("tls") || detail_l.contains("tls") => "tls_error",
            _ if reason_l.contains("dns") || detail_l.contains("dns") => "dns_error",
            _ => "upstream_error",
        },
    };
    Some(cat.to_string())
}

fn build_flow_events(
    record: &FlowRecord,
    is_tunnel: bool,
    protocol: &str,
) -> Vec<RequestTimelineEvent> {
    let mut events = vec![
        RequestTimelineEvent {
            offset_ms: 0,
            kind: "request.received".to_string(),
            detail: format!(
                "{} {}{} ({protocol})",
                if record.method.is_empty() {
                    "REQUEST"
                } else {
                    record.method.as_str()
                },
                record.host,
                record.path
            ),
        },
        RequestTimelineEvent {
            offset_ms: 0,
            kind: "route.decided".to_string(),
            detail: format!(
                "decision={} provider={}",
                if record.decision.is_empty() {
                    "passthrough"
                } else {
                    record.decision.as_str()
                },
                if record.provider.is_empty() {
                    "direct"
                } else {
                    record.provider.as_str()
                }
            ),
        },
    ];
    if let Some(fb) = &record.fallback {
        events.push(RequestTimelineEvent {
            offset_ms: 0,
            kind: "route.fallback".to_string(),
            detail: format!("{} -> {} ({})", fb.from, fb.to, fb.reason),
        });
    }
    for mw in &record.middleware_trace {
        events.push(RequestTimelineEvent {
            offset_ms: 0,
            kind: "middleware.executed".to_string(),
            detail: format!("{} ({:?}) {}us", mw.id, mw.status, mw.duration_us),
        });
    }
    if !is_tunnel {
        if let Some(first_ev) = record.first_event_ms {
            events.push(RequestTimelineEvent {
                offset_ms: first_ev,
                kind: "upstream.first_event".to_string(),
                detail: "first SSE event received".to_string(),
            });
        }
        if let Some(ttft) = record.ttft_ms {
            events.push(RequestTimelineEvent {
                offset_ms: ttft,
                kind: "upstream.ttft".to_string(),
                detail: "first token emitted".to_string(),
            });
        }
    }
    let final_kind = if is_tunnel {
        "tunnel.closed"
    } else if record.outcome != FlowOutcome::Completed || record.status >= 400 {
        "request.failed"
    } else {
        "response.completed"
    };
    events.push(RequestTimelineEvent {
        offset_ms: record.duration_ms,
        kind: final_kind.to_string(),
        detail: format!("status={} duration={}ms", record.status, record.duration_ms),
    });
    events.sort_by_key(|ev| ev.offset_ms);
    events
}

fn non_empty(value: String) -> Option<String> {
    if value.is_empty() { None } else { Some(value) }
}

fn matches_agent_filter(log: &RequestLog, agent: &str) -> bool {
    if log.agent_id.as_deref() == Some(agent) {
        return true;
    }
    if let Some(attr) = &log.application_attribution {
        return attr.app_id.as_deref() == Some(agent) || attr.app_name.eq_ignore_ascii_case(agent);
    }
    log.agent_label.eq_ignore_ascii_case(agent)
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
            dev: None,
            ..FlowRecord::default()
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
    fn dev_capture_maps_all_fields_and_is_absent_by_default() {
        // 默认模式：gateway 未采集 → `dev` 缺席，既有映射不变。
        let json = serde_json::to_value(flow_to_request_log(&sample_record())).unwrap();
        assert!(json.get("dev").is_none(), "{json}");
        assert!(json.get("reason").is_none() && json.get("detail").is_none());

        // 开发模式：FlowRecord 里被默认映射省略的字段全部落在 dev 下。
        let mut record = sample_record();
        record.reason = "rule:demo".into();
        record.detail = "route ok".into();
        record.model_source = "rule".into();
        record.adapter = "anthropic_messages".into();
        record.first_event_ms = Some(140);
        record.dev = Some(qioqio_contract::DevCapture {
            query: Some("beta=true&api_key=abcd…5678".into()),
            upstream_url: "https://provider.example/v1/messages?beta=true".into(),
            request_headers: vec![qioqio_contract::HeaderPair {
                name: "authorization".into(),
                value: "Bearer sk-a…7890".into(),
            }],
            upstream_request_headers: vec![],
            response_headers: vec![],
        });
        let log = flow_to_request_log(&record);
        let dev = log.dev.as_ref().expect("dev mapped");
        assert_eq!(dev.reason, "rule:demo");
        assert_eq!(dev.detail, "route ok");
        assert_eq!(dev.model_source, "rule");
        assert_eq!(dev.adapter, "anthropic_messages");
        assert_eq!(dev.connection_id, "conn-abc");
        assert_eq!(dev.listener, "mitm");
        assert!(dev.streaming);
        assert_eq!(dev.first_event_ms, Some(140));
        assert_eq!((dev.bytes_to_upstream, dev.bytes_to_client), (1024, 4096));
        assert_eq!(
            dev.capture.upstream_url,
            "https://provider.example/v1/messages?beta=true"
        );
        // JSON：dev 下 camelCase，DevCapture 字段与元数据同层展开。
        let json = serde_json::to_value(&log).unwrap();
        let dev = &json["dev"];
        assert_eq!(dev["modelSource"], "rule");
        assert_eq!(dev["connectionId"], "conn-abc");
        assert_eq!(dev["firstEventMs"], serde_json::json!(140));
        assert_eq!(dev["bytesToClient"], serde_json::json!(4096));
        assert_eq!(dev["query"], "beta=true&api_key=abcd…5678");
        assert_eq!(
            dev["upstreamUrl"],
            "https://provider.example/v1/messages?beta=true"
        );
        assert_eq!(dev["requestHeaders"][0]["name"], "authorization");
        assert_eq!(dev["requestHeaders"][0]["value"], "Bearer sk-a…7890");
        assert_eq!(dev["upstreamRequestHeaders"], serde_json::json!([]));
        assert_eq!(dev["responseHeaders"], serde_json::json!([]));
        // 序列化形状可原样反序列化（flatten 往返）。
        let round: RequestLog = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(round, log);
        // 无 query / 无 firstEventMs：缺席而非 null；空串字段照实保留为 ""。
        let mut bare = sample_record();
        bare.reason = String::new();
        bare.detail = String::new();
        bare.dev = Some(qioqio_contract::DevCapture {
            query: None,
            upstream_url: String::new(),
            request_headers: vec![],
            upstream_request_headers: vec![],
            response_headers: vec![],
        });
        let json = serde_json::to_value(flow_to_request_log(&bare)).unwrap();
        assert!(json["dev"].get("query").is_none());
        assert!(json["dev"].get("firstEventMs").is_none());
        assert_eq!(json["dev"]["reason"], "", "空值字段照实保留");
        assert_eq!(json["dev"]["detail"], "");
        assert_eq!(json["dev"]["requestHeaders"], serde_json::json!([]));
    }

    #[test]
    fn without_payload_strips_bodies_and_dev_only() {
        let mut log = flow_to_request_log(&sample_record());
        log.request_body = Some("{\"prompt\":\"hi\"}".into());
        log.response_body = Some("data: [DONE]\n\n".into());
        log.dev = Some(qioqio_contract::RequestLogDev {
            reason: String::new(),
            detail: String::new(),
            model_source: String::new(),
            adapter: String::new(),
            connection_id: "conn-abc".into(),
            listener: "mitm".into(),
            streaming: true,
            first_event_ms: None,
            bytes_to_upstream: 1024,
            bytes_to_client: 4096,
            capture: qioqio_contract::DevCapture {
                query: None,
                upstream_url: String::new(),
                request_headers: vec![],
                upstream_request_headers: vec![],
                response_headers: vec![],
            },
        });
        let summary = log.clone().without_payload();
        assert!(summary.request_body.is_none());
        assert!(summary.response_body.is_none());
        assert!(summary.dev.is_none());
        // 元数据原样。
        assert_eq!(summary.id, log.id);
        assert_eq!(summary.trace, log.trace);
        assert_eq!(summary.rule_id, log.rule_id);
        assert_eq!(summary.latency, log.latency);
        let json = serde_json::to_value(&summary).unwrap();
        for absent in ["requestBody", "responseBody", "dev"] {
            assert!(
                json.get(absent).is_none(),
                "{absent} must be absent: {json}"
            );
        }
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
        let (page, next) = store.query(2, None, None, None, None, false, false, None);
        assert_eq!(page.len(), 2);
        assert!(next.is_some(), "有更旧记录时给出 next_since_id");
        let oldest_in_page = next.as_deref().unwrap();
        let (older, next2) = store.query(
            2,
            Some(oldest_in_page),
            None,
            None,
            None,
            false,
            false,
            None,
        );
        assert_eq!(older.len(), 2);
        assert!(older[0].ts <= page[1].ts || older[0].id < page[1].id);
        assert!(next2.is_some());
        // q 过滤。
        let (hits, _) = store.query(10, None, None, None, None, false, false, Some("host-3"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].host, "host-3.example.com");
        // 单条。
        let by_id = store.get(&page[0].id).unwrap();
        assert_eq!(by_id.id, page[0].id);
        assert!(store.get("req-99999").is_none());
    }

    #[test]
    fn is_model_invocation_classifies_traffic() {
        let model_req = flow_to_request_log(&sample_record());
        assert!(model_req.is_model_invocation());

        // 失败的模型调用仍属于模型调用（有 endpoint / original_model）。
        let mut failed_model = flow_to_request_log(&sample_record());
        failed_model.status = RequestStatus::Error;
        failed_model.actual_model = None;
        failed_model.usage = None;
        assert!(failed_model.is_model_invocation());

        // 仅命中推理端点的模型调用（例如 Gemini passthrough / WebSocket）。
        let mut endpoint_only = flow_to_request_log(&sample_record());
        endpoint_only.original_model = None;
        endpoint_only.actual_model = None;
        endpoint_only.usage = None;
        endpoint_only.endpoint_id = Some("gemini-generate".into());
        assert!(endpoint_only.is_model_invocation());

        // pre-TLS CONNECT 隧道即便是已知 LLM host（带 endpoint_id）也不算模型调用。
        let mut tunnel = flow_to_request_log(&FlowRecord {
            connection_id: "conn-tun".into(),
            listener: "frontend",
            kind: qioqio_contract::FlowKind::Tunnel,
            endpoint_id: "anthropic-messages".into(),
            decision: "passthrough".into(),
            method: "CONNECT".into(),
            host: "api.anthropic.com".into(),
            port: 443,
            status: 200,
            duration_ms: 50,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        });
        assert!(!tunnel.is_model_invocation());
        tunnel.status = RequestStatus::Ok;
        assert!(
            !tunnel.is_model_invocation(),
            "CONNECT 方法也不应视为模型调用"
        );

        // 普通非推理 HTTP 流量（如 MCP 工具请求、遥测等）。
        let mcp_http = flow_to_request_log(&FlowRecord {
            connection_id: "conn-mcp".into(),
            listener: "mitm",
            kind: qioqio_contract::FlowKind::Http,
            decision: "passthrough".into(),
            method: "POST".into(),
            host: "open.bigmodel.cn".into(),
            port: 443,
            path: "/api/mcp/web_reader/mcp".into(),
            status: 200,
            duration_ms: 40,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        });
        assert!(!mcp_http.is_model_invocation());
    }

    #[test]
    fn store_query_model_only_filters_and_paginates() {
        let store = std::sync::Arc::new(RequestStore::new());
        let bus = std::sync::Arc::new(crate::events::EventBus::default());
        let bridge = FlowBridge::new(std::sync::Arc::clone(&store), bus);

        for i in 0..3 {
            let mut model_rec = sample_record();
            model_rec.host = format!("model-{i}.example.com");
            bridge.record(model_rec);

            bridge.record(FlowRecord {
                connection_id: format!("conn-mcp-{i}"),
                listener: "mitm",
                kind: qioqio_contract::FlowKind::Http,
                decision: "passthrough".into(),
                method: "POST".into(),
                host: "open.bigmodel.cn".into(),
                port: 443,
                path: "/api/mcp/zread/mcp".into(),
                status: 200,
                duration_ms: 10,
                outcome: FlowOutcome::Completed,
                ..FlowRecord::default()
            });

            bridge.record(FlowRecord {
                connection_id: format!("conn-tun-{i}"),
                listener: "frontend",
                kind: qioqio_contract::FlowKind::Tunnel,
                decision: "passthrough".into(),
                method: "CONNECT".into(),
                host: "mcp.figma.com".into(),
                port: 443,
                status: 200,
                duration_ms: 10,
                outcome: FlowOutcome::Completed,
                ..FlowRecord::default()
            });
        }

        assert_eq!(store.len(), 9);
        let (all_rows, _) = store.query(20, None, None, None, None, false, false, None);
        assert_eq!(all_rows.len(), 9);

        // model_only=true 下分页应跳过穿插的非模型流量，精准返回模型调用记录。
        let (page1, next1) = store.query(2, None, None, None, None, false, true, None);
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].host, "model-2.example.com");
        assert_eq!(page1[1].host, "model-1.example.com");
        assert!(next1.is_some());

        let (page2, next2) = store.query(2, next1.as_deref(), None, None, None, false, true, None);
        assert_eq!(page2.len(), 1);
        assert_eq!(page2[0].host, "model-0.example.com");
        assert!(next2.is_none());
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

    #[test]
    fn disk_backed_store_persists_and_clears_media_independently() {
        use base64::Engine as _;
        let home = std::env::temp_dir().join(format!(
            "qioqio-req-disk-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let paths = Paths::under(&home);
        paths.ensure_layout().unwrap();

        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        for i in 0..5000 {
            png.push(((i * 31 + 7) % 256) as u8);
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let req_json = serde_json::json!({
            "model": "claude-sonnet-4",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "保留这段文本"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}}
            ]}]
        })
        .to_string();

        {
            let store = std::sync::Arc::new(RequestStore::with_disk(&paths, 5120, 7));
            let bus = std::sync::Arc::new(crate::events::EventBus::default());
            let bridge = FlowBridge::new(std::sync::Arc::clone(&store), bus);
            let mut rec = sample_record();
            rec.request_body = Some(req_json);
            rec.response_body = Some("{\"ok\":true}".into());
            bridge.record(rec);
            store.flush();
            assert_eq!(store.len(), 1);
            let detail = store.get("req-1").unwrap();
            assert_eq!(detail.media_refs.len(), 1);
            assert!(
                detail
                    .request_body
                    .as_deref()
                    .unwrap()
                    .contains("保留这段文本")
            );
            let stats = store.storage_stats();
            assert_eq!(stats.limit_bytes, 5120 * 1024 * 1024);
            assert!(stats.media_bytes > 0);
        }

        // 模拟重启恢复：
        let reopened = RequestStore::with_disk(&paths, 5120, 7);
        assert_eq!(reopened.len(), 1);
        let cleared = reopened.clear_media();
        assert_eq!(cleared.cleared_items, 1);
        assert_eq!(cleared.stats.media_bytes, 0);
        let after = reopened.get("req-1").unwrap();
        assert!(after.media_refs[0].evicted);
        assert!(
            after
                .request_body
                .as_deref()
                .unwrap()
                .contains("保留这段文本")
        );
        assert_eq!(after.response_body.as_deref(), Some("{\"ok\":true}"));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn stage09_cost_honesty_usage_coverage_and_session_traceability() {
        let store = std::sync::Arc::new(RequestStore::new());
        let bus = std::sync::Arc::new(crate::events::EventBus::default());
        let bridge = FlowBridge::new(std::sync::Arc::clone(&store), bus);

        let models = ModelCatalogStore::in_memory(qioqio_policy::ModelSelectionStrategy::builtin());
        models
            .upsert_model(qioqio_contract::Model {
                id: "claude-sonnet-4".into(),
                label: "Claude Sonnet 4".into(),
                alias: None,
                context: "200k".into(),
                providers: vec!["anthropic".into()],
                enabled: true,
                api_family: None,
                default_route: None,
                provider_entries: Some(vec![qioqio_contract::ProviderModelEntry {
                    provider_id: "anthropic".into(),
                    provider_model_id: "claude-sonnet-4".into(),
                    api_family: None,
                    context_window: Some(200_000),
                    capabilities: None,
                    default_route: None,
                    enabled: true,
                    price_in_per_1m: Some(3.0),
                    price_out_per_1m: Some(15.0),
                    price_cache_read_per_1m: Some(0.3),
                    price_source: Some("official_pricing".into()),
                    price_updated_at: Some(1000.0),
                    price_verified: Some(true),
                }]),
            })
            .unwrap();

        // 1. 有价格表 + 有真实 usage（带 launch_session）
        let mut r_priced = sample_record();
        r_priced.session_id = "launch-sess-42".into();
        r_priced.provider = "anthropic".into();
        r_priced.actual_model = "claude-sonnet-4".into();
        r_priced.usage = Some(Usage::counts(
            1_000_000,
            100_000,
            200_000,
            UsageQuality::Upstream,
        ));
        bridge.record(r_priced);

        // 2. 缺失价格表（openrouter 未设价格；session 为空应标为 local_inferred）
        let mut r_unpriced = sample_record();
        r_unpriced.session_id = String::new();
        r_unpriced.provider = "openrouter".into();
        r_unpriced.actual_model = "unlisted-model".into();
        r_unpriced.usage = Some(Usage::counts(500, 100, 0, UsageQuality::Estimated));
        bridge.record(r_unpriced);

        // 3. 隧道透传：不计入用量桶但计入 coverage.unparsed_or_passthrough_requests
        bridge.record(FlowRecord {
            connection_id: "conn-tun".into(),
            listener: "frontend",
            kind: FlowKind::Tunnel,
            decision: "passthrough".into(),
            host: "pinned.example.com".into(),
            port: 443,
            method: "CONNECT".into(),
            ..FlowRecord::default()
        });

        let report = store.usage_with_pricing(None, None, UsageGroupBy::Provider, &models);
        let cov = report.coverage.as_ref().unwrap();
        assert_eq!(cov.total_requests, 3);
        assert_eq!(cov.observed_usage_requests, 2);
        assert_eq!(cov.unparsed_or_passthrough_requests, 1);
        assert_eq!(cov.priced_requests, 1);
        assert_eq!(cov.unpriced_requests, 1);

        let ant = report
            .buckets
            .iter()
            .find(|b| b.key == "anthropic")
            .unwrap();
        // (800_000 * 3 + 200_000 * 0.3 + 100_000 * 15) / 1e6 = 2.4 + 0.06 + 1.5 = 3.96
        assert!((ant.cost_estimate.unwrap() - 3.96).abs() < 1e-6);
        let or_b = report
            .buckets
            .iter()
            .find(|b| b.key == "openrouter")
            .unwrap();
        assert!(
            or_b.cost_estimate.is_none(),
            "missing price must stay None -> Unknown"
        );

        let sessions = store.list_sessions(None, None, None, None, 20, &models);
        assert_eq!(sessions.total, 2);
        let launch_sess = sessions
            .sessions
            .iter()
            .find(|s| s.session_id == "launch-sess-42")
            .unwrap();
        assert_eq!(launch_sess.session_source, "launch_session");
        let inferred_sess = sessions
            .sessions
            .iter()
            .find(|s| s.session_source == "local_inferred")
            .unwrap();
        assert!(inferred_sess.cost_estimate.is_none());

        let detail = store
            .get_session(&inferred_sess.session_id, &models)
            .unwrap();
        assert_eq!(detail.requests.len(), 1);
        assert!(detail.requests[0].request_body.is_none());
    }

    #[test]
    fn query_filtered_exclude_passthrough_filters_tunnels_and_passthrough_strategy() {
        let store = std::sync::Arc::new(RequestStore::new());
        let bus = std::sync::Arc::new(crate::events::EventBus::default());
        let bridge = FlowBridge::new(std::sync::Arc::clone(&store), bus);

        bridge.record(FlowRecord {
            connection_id: "conn-route".into(),
            listener: "mitm",
            kind: FlowKind::Http,
            decision: "route".into(),
            method: "POST".into(),
            host: "route.example.com".into(),
            port: 443,
            path: "/v1/messages".into(),
            status: 200,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        });
        bridge.record(FlowRecord {
            connection_id: "conn-keep".into(),
            listener: "mitm",
            kind: FlowKind::Http,
            decision: "keep".into(),
            method: "POST".into(),
            host: "keep.example.com".into(),
            port: 443,
            path: "/v1/chat/completions".into(),
            status: 200,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        });
        bridge.record(FlowRecord {
            connection_id: "conn-bypass".into(),
            listener: "mitm",
            kind: FlowKind::Http,
            decision: "bypass".into(),
            method: "GET".into(),
            host: "bypass.example.com".into(),
            port: 443,
            path: "/health".into(),
            status: 200,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        });
        bridge.record(FlowRecord {
            connection_id: "conn-pt-http".into(),
            listener: "mitm",
            kind: FlowKind::Http,
            decision: "passthrough".into(),
            method: "POST".into(),
            host: "pt-http.example.com".into(),
            port: 443,
            path: "/v1/messages".into(),
            status: 200,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        });
        bridge.record(FlowRecord {
            connection_id: "conn-tunnel".into(),
            listener: "frontend",
            kind: FlowKind::Tunnel,
            decision: "keep".into(),
            method: "POST".into(),
            host: "tunnel-kind.example.com".into(),
            port: 443,
            status: 200,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        });
        bridge.record(FlowRecord {
            connection_id: "conn-connect".into(),
            listener: "frontend",
            kind: FlowKind::Http,
            decision: "keep".into(),
            method: "CONNECT".into(),
            host: "connect-method.example.com".into(),
            port: 443,
            status: 200,
            outcome: FlowOutcome::Completed,
            ..FlowRecord::default()
        });

        let (all_rows, _, all_total) = store.query_filtered(&RequestFilter {
            limit: 20,
            ..RequestFilter::default()
        });
        assert_eq!(all_total, 6);
        assert_eq!(all_rows.len(), 6);

        let (filtered_rows, _, filtered_total) = store.query_filtered(&RequestFilter {
            limit: 20,
            exclude_passthrough: true,
            ..RequestFilter::default()
        });
        assert_eq!(filtered_total, 3);
        let hosts: Vec<&str> = filtered_rows.iter().map(|r| r.host.as_str()).collect();
        assert_eq!(
            hosts,
            vec![
                "bypass.example.com",
                "keep.example.com",
                "route.example.com"
            ]
        );
    }
}
