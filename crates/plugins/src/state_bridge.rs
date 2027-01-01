//! Plugin-internal decoupling bridge (`crates/plugins` only — zero changes to `crates/core/`).
//!
//! Prevents mesh coupling between `M01` / `M05` / `M07` / `M11` and the split state plugins
//! (`M04` collaborative semantic blackboard vs `M14` zero-free-text frontier & evidence ledger):
//! - [`StopGateProvider`]: evaluated uniformly by `M07::on_stop`.
//! - [`DigestAnchorProvider`]: queried by `M05::pre_compact` for compact (`<= 300`-token) state anchors.
//! - [`FrontierSinkHandle`]: injected into `M01` if and only if `M14` is mounted on the session.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardStore, BudgetLimits, BudgetUsage, CoreResult, EventEnvelope, EventId,
    EventLog, FollowUpTask, ModelStreamUpdate, PluginContext, SessionId, SessionState,
    SessionStatus, SteeringMessage, TokenUsage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Single source of truth for cross-plugin runtime constants and environment variable names.
pub mod consts {
    /// Environment variable pointing subprocesses to the append-only JSONL frontier sink file.
    pub const ENV_FRONTIER_SINK: &str = "QIOQIO_FRONTIER_SINK";
    /// Environment variable pointing cold workers to the campaign-wide shared read-only artifact store.
    pub const ENV_ARTIFACTS_DIR: &str = "QIOQIO_ARTIFACTS_DIR";
    /// Default workspace-relative directory for lossless raw tool output spills.
    pub const DEFAULT_SPILLS_DIR_REL: &str = ".qioqio/spills";
    /// Directory basename for campaign-wide shared read-only artifacts co-located with blackboard state.
    pub const ARTIFACTS_DIR_NAME: &str = "artifacts";
    /// Subdirectory basename inside `$QIOQIO_ARTIFACTS_DIR` storing SHA-256 deduplicated executed payloads.
    pub const INVOCATIONS_SUBDIR: &str = "invocations";
    /// Default runtime-relative directory for campaign-wide shared read-only artifacts.
    pub const DEFAULT_ARTIFACTS_DIR_REL: &str = ".qioqio/artifacts";
    /// Default runtime-relative directory holding ephemeral per-worker isolated `$PWD` directories.
    pub const DEFAULT_WORKER_SCRATCH_DIR_REL: &str = ".qioqio/worker_scratch";
    /// Default filename for the session-scoped frontier sink JSONL sidecar.
    pub const FRONTIER_SINK_FILENAME: &str = "frontier_sink.jsonl";
    /// Default interval (seconds) between transient liveness heartbeat flushes when stdout is quiet.
    pub const DEFAULT_LIVENESS_HEARTBEAT_INTERVAL_SECS: u64 = 15;
}

/// Strongly typed metadata recorded when `M13` or `M05` spills raw tool output to disk.
/// Enables `M05` compaction to resolve spilled artifacts by `tool_call_id` with zero regex
/// parsing of display text (spoofed `[Spill: ...]` literals inside stdout are ignored).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpillRecord {
    pub tool_call_id: String,
    pub tool_name: String,
    pub path: PathBuf,
    pub byte_len: u64,
    pub line_count: usize,
    #[serde(default)]
    pub physical_hint: String,
}

/// Thread-safe in-process registry shared between `M13` (producer) and `M05` (consumer).
#[derive(Debug, Default)]
pub struct SpillRegistry {
    by_call_id: StdMutex<HashMap<String, SpillRecord>>,
}

impl SpillRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, record: SpillRecord) {
        if record.tool_call_id.trim().is_empty() {
            return;
        }
        let mut guard = self
            .by_call_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(record.tool_call_id.clone(), record);
    }

    pub fn get_by_tool_call_id(&self, tool_call_id: &str) -> Option<SpillRecord> {
        let guard = self
            .by_call_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(tool_call_id).cloned()
    }

    pub fn len(&self) -> usize {
        let guard = self
            .by_call_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Maximum character budget (~300 tokens) for any single [`DigestAnchorProvider`] snapshot.
pub const MAX_DIGEST_ANCHOR_CHARS: usize = 1_200;

/// Maximum character budget for a compact passive fact recall snippet injected on state events.
pub const MAX_FACT_RECALL_CHARS: usize = 900;

/// Uniform stop-gate verdict returned by state plugins (`M04`, `M14`, etc.) to `M07::on_stop`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopDecision {
    Allow,
    Block {
        reason: String,
        remaining_high_priority: usize,
    },
}

impl StopDecision {
    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// Plugin-layer stop-gate provider consumed by `M07::DeterministicVerifierPlugin`.
#[async_trait]
pub trait StopGateProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    async fn check_stop_gate(&self, ctx: &PluginContext) -> CoreResult<StopDecision>;
}

/// Plugin-layer compact state anchor provider consumed by `M05::ContextHygienePlugin`.
#[async_trait]
pub trait DigestAnchorProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    /// Renders a compact (`<= 300` tokens / `<= 1200` chars) state snapshot for compaction headers.
    async fn render_digest_anchor(&self, ctx: &PluginContext) -> CoreResult<Option<String>>;
}

/// Plugin-layer read-only compact fact recall provider implemented by `M15::FactCloudPlugin`
/// and optionally consumed by event-driven controllers (such as `M17::RadixControlPlugin`).
#[async_trait]
pub trait FactRecallProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    /// Returns `false` when recall/hints are disabled (e.g. blind-safe `harvest_only` mode).
    fn is_recall_enabled(&self) -> bool {
        true
    }
    /// Default number of complete, untruncated facts eligible per passive recall batch
    /// (configured by the active scenario profile; defaults to `3`).
    fn default_recall_limit(&self) -> usize {
        3
    }
    /// Queries authorized read vaults against one or more concise observed cues and returns
    /// a compact, epistemically separated summary (`<= max_chars`), or `None` when disabled,
    /// unavailable, or zero relevant facts match.
    fn recall_compact(
        &self,
        ctx: &PluginContext,
        cues: &[String],
        limit: usize,
        max_chars: usize,
    ) -> Option<String>;

    /// Async context-aware recall hook used when `SemanticSieve` is active: allows an auxiliary
    /// model to rerank coarse FTS5/catalog candidates against `task_context`, falling back to
    /// deterministic [`Self::recall_compact`] when disabled or unavailable.
    async fn select_facts_for_context(
        &self,
        ctx: &PluginContext,
        _task_context: &str,
        cues: &[String],
        limit: usize,
        max_chars: usize,
    ) -> Option<String> {
        self.recall_compact(ctx, cues, limit, max_chars)
    }
}

/// Domain-agnostic surface candidate passed from `M01` static indexers into `M14` / `M17` via
/// [`FrontierSinkHandle`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BridgeSinkRecord {
    pub uri: String,
    #[serde(default)]
    pub dims: Vec<String>,
    /// `"confirmed"` | `"inferred"` | `"isolated_noise"`
    #[serde(default = "default_bridge_trust")]
    pub trust: String,
    #[serde(default)]
    pub meta: Option<Value>,
}

fn default_bridge_trust() -> String {
    "inferred".to_owned()
}

impl Default for BridgeSinkRecord {
    fn default() -> Self {
        Self {
            uri: String::new(),
            dims: Vec::new(),
            trust: default_bridge_trust(),
            meta: None,
        }
    }
}

impl BridgeSinkRecord {
    fn set_meta_field(mut self, key: &str, value: Value) -> Self {
        let mut obj = match self.meta.take() {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        obj.insert(key.to_owned(), value);
        self.meta = Some(Value::Object(obj));
        self
    }

    pub fn with_vantage(self, vantage: impl Into<String>) -> Self {
        self.set_meta_field("vantage", Value::String(vantage.into()))
    }

    pub fn vantage(&self) -> Option<&str> {
        self.meta
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|m| m.get("vantage"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn with_priority(self, priority: u8) -> Self {
        self.set_meta_field("priority", Value::from(priority))
    }

    pub fn priority(&self) -> Option<u8> {
        self.meta
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|m| m.get("priority"))
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
    }

    pub fn with_source(self, source: impl Into<String>) -> Self {
        self.set_meta_field("source", Value::String(source.into()))
    }

    pub fn source(&self) -> Option<&str> {
        self.meta
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|m| m.get("source"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn with_reopen_trigger(self, trigger: Value) -> Self {
        self.set_meta_field("reopen_trigger", trigger)
    }

    pub fn reopen_trigger(&self) -> Option<&Value> {
        self.meta
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|m| m.get("reopen_trigger"))
    }
}

/// Batch ingestion summary returned by [`FrontierSinkHandle::ingest_records`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeSinkReport {
    pub records_ingested: usize,
    pub cells_created: usize,
    pub cells_updated: usize,
}

/// Standardized batch surface ingestion handle exposed by `M14` and `M17`, injected into `M01`
/// strictly when `M14` or `M17` is mounted on the active session.
#[async_trait]
pub trait FrontierSinkHandle: Send + Sync {
    async fn ingest_records(
        &self,
        store: &dyn BlackboardStore,
        records: &[BridgeSinkRecord],
        default_dims: &[&str],
        evidence_event_id: Option<&str>,
        author: &AgentId,
    ) -> CoreResult<BridgeSinkReport>;
}

/// Pause signal broadcast to long-running `M17` / subagent controllers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseState {
    pub paused: bool,
    /// When `true`, caller requested releasing `SessionWriteLock` for cold suspend/resume.
    pub release_lock: bool,
    /// When `true`, unblocks a hot-paused unit immediately for cancellation or shutdown.
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<u64>,
}

/// Shared compaction fatigue counter updated by `M05` (`pre_compact`) and observed by `M17`.
#[derive(Clone, Debug, Default)]
pub struct CompactionFatigueCounter {
    count: Arc<AtomicUsize>,
}

impl CompactionFatigueCounter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_compaction(&self) -> usize {
        self.count.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn count(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    pub fn reset(&self) {
        self.count.store(0, Ordering::Release);
    }
}

/// Domain-agnostic asset synchronization payload exchanged between `M17` and `M16`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeAssetInput {
    pub title: String,
    pub kind: String,
    pub status: String,
    pub vantage: String,
    pub scope_dims: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default)]
    pub source_unit_id: Option<String>,
}

/// Summary returned by [`AssetSyncProvider::sync_frontier_assets`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeAssetSyncReport {
    pub upserted_ids: Vec<String>,
    pub skipped: usize,
}

/// Plugin-layer bridge for bidirectional asset synchronization between `M16` and `M17`.
#[async_trait]
pub trait AssetSyncProvider: Send + Sync {
    /// Pulls project/session open frontier & verified asset anchors at `M17::before_agent` startup
    /// (excluding `Sensitivity::Secret` payloads and respecting `untrusted_repo`).
    async fn pull_startup_context(
        &self,
        ctx: &PluginContext,
        max_items: usize,
    ) -> CoreResult<Vec<BridgeAssetInput>>;

    /// Syncs frontier/finding assets into the session Asset Space (`M16`) with automatic M10 redaction
    /// and strict non-promotion of `Sensitivity::Secret` entries (`before_agent`/sink & `after_agent`).
    async fn sync_frontier_assets(
        &self,
        ctx: &PluginContext,
        items: &[BridgeAssetInput],
    ) -> CoreResult<BridgeAssetSyncReport>;

    /// Returns a compact, redacted JSON/Markdown digest of `M16` session assets suitable for
    /// Clean-Epoch Continuity prompts (`<= max_chars`).
    async fn render_compact_asset_index(
        &self,
        ctx: &PluginContext,
        max_chars: usize,
    ) -> CoreResult<Option<String>>;
}

/// Safely clips a digest anchor to `max_chars` without splitting UTF-8 code points.
pub fn clip_digest_anchor(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

/// Point-in-time snapshot of real in-process streaming and tool execution activity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivenessSnapshot {
    pub stream_deltas: u64,
    pub tool_io_pulses: u64,
    pub in_flight_llm: usize,
    pub in_flight_tools: usize,
}

impl LivenessSnapshot {
    /// Total real I/O pulses observed (strictly driven by upstream deltas and tool boundaries).
    pub fn total_pulses(self) -> u64 {
        self.stream_deltas.saturating_add(self.tool_io_pulses)
    }
}

/// Lock-free transient liveness tracker shared across the session stream writer, `FrontierDriver`,
/// cold workers, Wave 0 seed, and streaming `Synthesizer`.
///
/// Never persists to `events.jsonl` and never mutates session `head_event_id`.
/// Pulses are incremented strictly by real upstream I/O progress so true deadlocks stay silent.
#[derive(Debug, Default)]
pub struct LivenessTracker {
    stream_deltas: AtomicU64,
    tool_io_pulses: AtomicU64,
    in_flight_llm: AtomicUsize,
    in_flight_tools: AtomicUsize,
}

impl LivenessTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_llm_delta(&self) {
        self.stream_deltas.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_tool_io(&self) {
        self.tool_io_pulses.fetch_add(1, Ordering::Relaxed);
    }

    pub fn enter_llm_stream(self: &Arc<Self>) -> InFlightLlmGuard {
        self.in_flight_llm.fetch_add(1, Ordering::Relaxed);
        InFlightLlmGuard {
            tracker: Arc::clone(self),
        }
    }

    pub fn enter_tool_exec(self: &Arc<Self>) -> InFlightToolGuard {
        self.in_flight_tools.fetch_add(1, Ordering::Relaxed);
        self.record_tool_io();
        InFlightToolGuard {
            tracker: Arc::clone(self),
        }
    }

    pub fn snapshot(&self) -> LivenessSnapshot {
        LivenessSnapshot {
            stream_deltas: self.stream_deltas.load(Ordering::Relaxed),
            tool_io_pulses: self.tool_io_pulses.load(Ordering::Relaxed),
            in_flight_llm: self.in_flight_llm.load(Ordering::Relaxed),
            in_flight_tools: self.in_flight_tools.load(Ordering::Relaxed),
        }
    }
}

/// RAII guard decrementing `in_flight_llm` when an LLM stream exits.
pub struct InFlightLlmGuard {
    tracker: Arc<LivenessTracker>,
}

impl Drop for InFlightLlmGuard {
    fn drop(&mut self) {
        self.tracker.in_flight_llm.fetch_sub(1, Ordering::Relaxed);
    }
}

/// RAII guard decrementing `in_flight_tools` and recording completion pulse on exit.
pub struct InFlightToolGuard {
    tracker: Arc<LivenessTracker>,
}

impl Drop for InFlightToolGuard {
    fn drop(&mut self) {
        self.tracker.in_flight_tools.fetch_sub(1, Ordering::Relaxed);
        self.tracker.record_tool_io();
    }
}

/// Thin `SessionState` wrapper that counts real `ModelStreamUpdate::Delta(_)` chunks in a shared
/// [`LivenessTracker`] without writing any transient heartbeat records to durable `events.jsonl`.
pub struct LivenessObservingSession {
    inner: Arc<dyn SessionState>,
    liveness: Arc<LivenessTracker>,
}

impl LivenessObservingSession {
    pub fn wrap(inner: Arc<dyn SessionState>, liveness: Arc<LivenessTracker>) -> Arc<dyn SessionState> {
        Arc::new(Self { inner, liveness })
    }
}

#[async_trait]
impl SessionState for LivenessObservingSession {
    fn session_id(&self) -> &SessionId {
        self.inner.session_id()
    }

    fn event_log(&self) -> Arc<dyn EventLog> {
        self.inner.event_log()
    }

    fn observe_model_stream(&self, request_id: &EventId, update: ModelStreamUpdate) {
        if matches!(update, ModelStreamUpdate::Delta(_)) {
            self.liveness.record_llm_delta();
        }
        self.inner.observe_model_stream(request_id, update);
    }

    async fn status(&self) -> SessionStatus {
        self.inner.status().await
    }

    async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
        self.inner.set_status(status).await
    }

    async fn head_event(&self) -> CoreResult<Option<EventId>> {
        self.inner.head_event().await
    }

    async fn append_event(&self, event: EventEnvelope) -> CoreResult<EventId> {
        self.inner.append_event(event).await
    }

    async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
        self.inner.rollback_to(event_id).await
    }

    async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
        self.inner.enqueue_followup(task).await
    }

    async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
        self.inner.pop_followup().await
    }

    async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
        self.inner.push_steering(msg).await
    }

    async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
        self.inner.drain_steering().await
    }

    async fn budget_limits(&self) -> BudgetLimits {
        self.inner.budget_limits().await
    }

    async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()> {
        self.inner.set_budget_limits(limits).await
    }

    async fn budget_usage(&self) -> BudgetUsage {
        self.inner.budget_usage().await
    }

    async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()> {
        self.inner.record_usage(usage).await
    }

    async fn increment_step(&self) -> CoreResult<usize> {
        self.inner.increment_step().await
    }

    async fn pinned_constraints(&self) -> Vec<String> {
        self.inner.pinned_constraints().await
    }

    async fn pin_constraint(&self, rule: String) -> CoreResult<()> {
        self.inner.pin_constraint(rule).await
    }
}
