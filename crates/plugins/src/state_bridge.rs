//! Plugin-internal decoupling bridge (`crates/plugins` only — zero changes to `crates/core/`).
//!
//! Prevents mesh coupling between `M01` / `M05` / `M07` / `M11` and the split state plugins
//! (`M04` collaborative semantic blackboard vs `M14` zero-free-text frontier & evidence ledger):
//! - [`StopGateProvider`]: evaluated uniformly by `M07::on_stop`.
//! - [`DigestAnchorProvider`]: queried by `M05::pre_compact` for compact (`<= 300`-token) state anchors.
//! - [`FrontierSinkHandle`]: injected into `M01` if and only if `M14` is mounted on the session.

use async_trait::async_trait;
use qioqio_core::{AgentId, BlackboardStore, CoreResult, PluginContext};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
