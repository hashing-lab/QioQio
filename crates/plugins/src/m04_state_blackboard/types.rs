use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardLayer, IntentClaim, fnv1a_hex,
};
use serde::{Deserialize, Serialize};

pub const PLUGIN_ID: &str = "m04_state_blackboard";
pub const ATTEMPT_KEY_PREFIX: &str = "evidence/attempt/";
pub const DELIVERABLE_KEY_PREFIX: &str = "evidence/deliverable/";
pub const LEDGER_QUERY_TOP_K: usize = 10_000;

/// Upper bound for an intent-lock lease taken from tools, MCP arguments, the CLI or config.
///
/// `IntentClaim::is_expired_at` lives in the frozen `qioqio-core` crate and panics
/// (`TimeDelta::seconds out of bounds`) for leases above ~9.2e15 s, which bricks the store
/// (RT-CORE-01). Every entry point outside core therefore clamps first.
pub const MAX_INTENT_LEASE_SECS: u64 = 365 * 24 * 60 * 60;

/// Clamps an externally supplied lease to [`MAX_INTENT_LEASE_SECS`].
pub fn clamp_intent_lease_secs(secs: u64) -> u64 {
    secs.min(MAX_INTENT_LEASE_SECS)
}

pub(crate) fn default_auto_project_layers() -> Vec<BlackboardLayer> {
    vec![BlackboardLayer::Core, BlackboardLayer::Working]
}

fn default_circuit_breaker_strikes() -> u32 {
    3
}

fn default_isomorphic_damping_threshold() -> usize {
    5
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackboardPluginConfig {
    pub core_top_k: usize,
    pub working_top_k: usize,
    pub archive_top_k: usize,
    pub intents_top_k: usize,
    pub max_projection_chars: usize,
    pub default_lease_secs: u64,
    #[serde(default = "default_auto_project_layers")]
    pub auto_project_layers: Vec<BlackboardLayer>,
    #[serde(default)]
    pub enable_frontier_matrix: bool,
    #[serde(default = "default_circuit_breaker_strikes")]
    pub circuit_breaker_strikes: u32,
    #[serde(default)]
    pub enable_lease_invalidation: bool,
    #[serde(default = "default_isomorphic_damping_threshold")]
    pub isomorphic_damping_threshold: usize,
}

impl Default for BlackboardPluginConfig {
    fn default() -> Self {
        Self {
            core_top_k: 8,
            working_top_k: 12,
            archive_top_k: 8,
            intents_top_k: 16,
            max_projection_chars: 6_000,
            default_lease_secs: 120,
            auto_project_layers: default_auto_project_layers(),
            enable_frontier_matrix: false,
            circuit_breaker_strikes: default_circuit_breaker_strikes(),
            enable_lease_invalidation: false,
            isomorphic_damping_threshold: default_isomorphic_damping_threshold(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackboardLedgerOptions {
    pub enforce_evidence_events: bool,
    pub auto_downgrade_env_error: bool,
    pub reopen_scoped_on_new_fact: bool,
    pub expose_ledger_tools: bool,
}

impl Default for BlackboardLedgerOptions {
    fn default() -> Self {
        Self {
            enforce_evidence_events: true,
            auto_downgrade_env_error: true,
            reopen_scoped_on_new_fact: true,
            expose_ledger_tools: false,
        }
    }
}

impl BlackboardLedgerOptions {
    pub fn with_enforce_evidence_events(mut self, enabled: bool) -> Self {
        self.enforce_evidence_events = enabled;
        self
    }

    pub fn with_auto_downgrade_env_error(mut self, enabled: bool) -> Self {
        self.auto_downgrade_env_error = enabled;
        self
    }

    pub fn with_reopen_scoped_on_new_fact(mut self, enabled: bool) -> Self {
        self.reopen_scoped_on_new_fact = enabled;
        self
    }

    pub fn with_expose_ledger_tools(mut self, enabled: bool) -> Self {
        self.expose_ledger_tools = enabled;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceGrade {
    HardClosed,
    ScopedTried,
    EnvError,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Active,
    ReopenCandidate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputScope {
    pub count: usize,
    pub hash: String,
    pub summary: String,
}

impl InputScope {
    pub fn new(count: usize, hash: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            count,
            hash: hash.into(),
            summary: summary.into(),
        }
    }

    pub fn from_items(items: &[&str], summary: impl Into<String>) -> Self {
        let joined = items.join("\n");
        Self {
            count: items.len(),
            hash: fnv1a_hex(joined.as_bytes()),
            summary: summary.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptRecord {
    pub id: String,
    pub target: String,
    pub vector: String,
    pub input_scope: InputScope,
    pub grade: EvidenceGrade,
    pub status: AttemptStatus,
    pub evidence_event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_snapshot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub from_facts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopened_by_fact: Option<String>,
    pub author: AgentId,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptWriteRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub target: String,
    pub vector: String,
    pub input_scope: InputScope,
    pub requested_grade: EvidenceGrade,
    pub evidence_event_id: String,
    #[serde(default)]
    pub from_facts: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    pub author: AgentId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptGateDecision {
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_grade: Option<EvidenceGrade>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptWriteOutcome {
    pub recorded: bool,
    pub deduplicated_or_blocked: bool,
    pub downgraded_to_env_error: bool,
    pub record: AttemptRecord,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactWriteOutcome {
    pub key: String,
    pub version: u64,
    pub reopened_attempt_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliverableStatus {
    Pending,
    Verified,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverableRecord {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub value: String,
    pub value_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default)]
    pub from_facts: Vec<String>,
    pub status: DeliverableStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_detail: Option<String>,
    pub author: AgentId,
    pub recorded_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverableWriteRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub kind: String,
    pub value: String,
    #[serde(default)]
    pub evidence_event_id: Option<String>,
    #[serde(default)]
    pub from_facts: Vec<String>,
    pub author: AgentId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlackboardDagNode {
    pub id: String,
    pub label: String,
    pub node_type: String,
    pub layer: BlackboardLayer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<EvidenceGrade>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub from_facts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_scope: Option<InputScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_snapshot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackboardDagEdge {
    pub from: String,
    pub to: String,
    pub relation: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Blackboard {
    pub entries: Vec<BlackboardEntry>,
    pub intents: Vec<IntentClaim>,
    pub attempts: Vec<AttemptRecord>,
    pub deliverables: Vec<DeliverableRecord>,
    pub nodes: Vec<BlackboardDagNode>,
    pub edges: Vec<BlackboardDagEdge>,
}
