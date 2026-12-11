//! Plugin-internal decoupling bridge (`crates/plugins` only — zero changes to `crates/core/`).
//!
//! Prevents mesh coupling between `M01` / `M05` / `M07` / `M11` and the split state plugins
//! (`M04` collaborative semantic blackboard vs `M14` zero-free-text frontier & evidence ledger):
//! - [`StopGateProvider`]: evaluated uniformly by `M07::on_stop`.
//! - [`DigestAnchorProvider`]: queried by `M05::pre_compact` for compact (`<= 300`-token) state anchors.
//! - [`FrontierSinkHandle`]: injected into `M01` if and only if `M14` is mounted on the session.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex as StdMutex;

use async_trait::async_trait;
use qioqio_core::{AgentId, BlackboardStore, CoreResult, PluginContext};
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
    /// Default runtime-relative directory for campaign-wide shared read-only artifacts.
    pub const DEFAULT_ARTIFACTS_DIR_REL: &str = ".qioqio/artifacts";
    /// Default runtime-relative directory holding ephemeral per-worker isolated `$PWD` directories.
    pub const DEFAULT_WORKER_SCRATCH_DIR_REL: &str = ".qioqio/worker_scratch";
    /// Default filename for the session-scoped frontier sink JSONL sidecar.
    pub const FRONTIER_SINK_FILENAME: &str = "frontier_sink.jsonl";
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

/// Domain-agnostic surface candidate passed from `M01` static indexers into `M14` via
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

/// Batch ingestion summary returned by [`FrontierSinkHandle::ingest_records`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeSinkReport {
    pub records_ingested: usize,
    pub cells_created: usize,
    pub cells_updated: usize,
}

/// Standardized batch surface ingestion handle exposed by `M14` and injected into `M01`
/// strictly when `M14` is mounted on the active session.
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
