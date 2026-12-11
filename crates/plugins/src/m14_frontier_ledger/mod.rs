//! `M14` (`m14_frontier_ledger`): zero-free-text pure frontier coverage & strong-evidence ledger.
//!
//! Physically isolated from `M04` (`m04_state_blackboard`):
//! - Exposes **zero** free-text note, scratchpad, todo, or next-step advice tools or fields.
//! - Maintains a 2-D [`FrontierMatrix`] (`(surface_key, dimension)`) with `Confirmed` /
//!   `Inferred` / `IsolatedNoise` confidence gating, `ScopedTried` fingerprint deduplication,
//!   `0.25^k` zero-gain exponential decay (floor `0.005`), false-negative shallow-error guardrails,
//!   and `0.1x` zero-entropy sibling damping.
//! - Maintains [`EvidenceRecord`] (mandatory `evidence_event_id` + optional `.spills/` pointer)
//!   and [`ProtocolInvariant`] (max 10 global rules, `<= 120` chars each).
//! - Streams `$QIOQIO_FRONTIER_SINK` JSONL sidecar deltas incrementally after every tool call.
//! - Implements `state_bridge::{StopGateProvider, DigestAnchorProvider, FrontierSinkHandle}`.

pub mod governance;
pub mod ledger;
pub mod matrix;
pub mod policy;
pub mod sink;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, BlackboardLayer, BlackboardOp, BlackboardStore, ChatMessage,
    CoreError, CoreResult, Durability, EventEnvelope, EventLog, EventPayload, HarnessPlugin,
    HookDecision, ModelHookContext, PluginContext, PluginMetadata, Tool, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state_bridge::{
    BridgeSinkRecord, BridgeSinkReport, DigestAnchorProvider, FrontierSinkHandle, StopDecision,
    StopGateProvider,
};

pub use governance::{
    ASSET_LEASE_KEY_PREFIX, AssetLeaseRecord, AssetStatus, ISOMORPHIC_DAMPING_FACTOR,
    ISOMORPHIC_DAMPING_THRESHOLD, PREFIX_DAMPING_KEY_PREFIX, PrefixDampingRecord,
    asset_lease_storage_key, format_synthesis_footer, invalidate_assets_from_tool_output,
    is_entry_stale, load_active_assets, load_prefix_damping_map, mark_asset_stale,
    observe_prefix_response, prefix_damping_storage_key, register_asset_lease,
    retire_frontier_cells, supersede_entries,
};
pub use ledger::{
    EVIDENCE_KEY_PREFIX, EvidenceKind, EvidenceRecord, EvidenceWriteInput, EvidenceWriteOutcome,
    INVARIANT_KEY_PREFIX, MAX_PROTOCOL_INVARIANT_CHARS, MAX_PROTOCOL_INVARIANTS, ProtocolInvariant,
    ReopenScope, canonical_deliverable_fingerprint, count_externally_verified_deliverables,
    count_interesting_primitives, count_verified_deliverables, emit_m14_ledger_log,
    evidence_storage_key, format_evidence_log_line, format_frontier_cell_line,
    format_frontier_status_banner, invariant_storage_key, load_active_evidence,
    load_protocol_invariants, record_evidence, register_protocol_invariant,
    render_m14_digest_anchor, retire_protocol_invariant,
};
pub use matrix::{
    DECOY_FLOOR, DEFAULT_CIRCUIT_BREAKER_STRIKES, DEFAULT_MAX_ENV_ERROR_RETRIES, DEFAULT_PRIORITY,
    FRONTIER_CELL_PREFIX, FrontierCell, FrontierCellState, FrontierCellUpdate, FrontierMatrix,
    FrontierSummary, FrontierTrust, FrontierUpdateKind, FrontierUpdateResult, INFERRED_PRIORITY,
    derive_path_prefix, frontier_cell_key, is_shallow_syntax_or_gateway_error,
    load_frontier_summary,
};
pub use policy::{
    EXPONENTIAL_DECAY_BASE, FrontierWavePhase, MIN_DECAYED_PRIORITY, ProbeDisposition,
    REOPEN_PRIORITY_BONUS, ScopeDescriptor, ScopeDigest, ScopeDuplicateCheck, TriedScopeRecord,
    canonicalize_surface_key, cell_tried_scope_keys, check_duplicate_scope,
    compute_effective_priority, exponential_backoff_multiplier, has_active_differential_signal,
    is_bounded_subset_scope, is_expandable_scoped_cell, is_mutating_frontier_cell,
    normalize_surface_identity, rank_frontier_queue, rank_frontier_queue_with_options,
};
pub use sink::{
    DEFAULT_SINK_DIMENSIONS, FRONTIER_SINK_ENV_VAR, FrontierSinkRecord, FrontierSinkReport,
    FrontierUpsertTool, M14FrontierSinkHandle, MAX_SINK_RECORDS_PER_CALL, ingest_frontier_records,
    ingest_frontier_sink_delta,
};

pub const PLUGIN_ID: &str = "m14_frontier_ledger";

fn default_max_projection_chars() -> usize {
    6_000
}

fn default_strikes() -> u32 {
    DEFAULT_CIRCUIT_BREAKER_STRIKES
}

fn default_true() -> bool {
    true
}

fn default_damping_threshold() -> usize {
    ISOMORPHIC_DAMPING_THRESHOLD
}

fn default_sink_dims() -> Vec<String> {
    DEFAULT_SINK_DIMENSIONS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontierLedgerConfig {
    #[serde(default = "default_max_projection_chars")]
    pub max_projection_chars: usize,
    #[serde(default = "default_strikes")]
    pub circuit_breaker_strikes: u32,
    #[serde(default = "default_true")]
    pub enable_lease_invalidation: bool,
    #[serde(default = "default_damping_threshold")]
    pub isomorphic_damping_threshold: usize,
    #[serde(default = "default_true")]
    pub enforce_evidence_events: bool,
    #[serde(default = "default_sink_dims")]
    pub default_sink_dimensions: Vec<String>,
}

impl Default for FrontierLedgerConfig {
    fn default() -> Self {
        Self {
            max_projection_chars: default_max_projection_chars(),
            circuit_breaker_strikes: default_strikes(),
            enable_lease_invalidation: true,
            isomorphic_damping_threshold: default_damping_threshold(),
            enforce_evidence_events: true,
            default_sink_dimensions: default_sink_dims(),
        }
    }
}

pub struct FrontierLedgerPlugin {
    meta: PluginMetadata,
    config: FrontierLedgerConfig,
    lease_invalidation_enabled: AtomicBool,
    fallback_store: Arc<dyn BlackboardStore>,
    sink_cursors: Arc<StdMutex<HashMap<PathBuf, u64>>>,
    wave_evidence_signals: Arc<StdMutex<HashMap<qioqio_core::SessionId, usize>>>,
}

impl FrontierLedgerPlugin {
    pub fn new(config: FrontierLedgerConfig, fallback_store: Arc<dyn BlackboardStore>) -> Self {
        let lease_invalidation_enabled = AtomicBool::new(config.enable_lease_invalidation);
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "frontier_ledger".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Zero-free-text 2-D FrontierMatrix, strong EvidenceRecord ledger, ProtocolInvariants, exponential backoff & $QIOQIO_FRONTIER_SINK ingestion.".to_owned(),
            },
            config,
            lease_invalidation_enabled,
            fallback_store,
            sink_cursors: Arc::new(StdMutex::new(HashMap::new())),
            wave_evidence_signals: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn config(&self) -> &FrontierLedgerConfig {
        &self.config
    }

    pub fn set_lease_invalidation_enabled(&self, enabled: bool) {
        self.lease_invalidation_enabled
            .store(enabled, Ordering::Relaxed);
    }

    pub fn sink_handle(&self) -> Arc<dyn FrontierSinkHandle> {
        Arc::new(M14FrontierSinkHandle)
    }

    pub fn record_evidence_signal(&self, session_id: &qioqio_core::SessionId, delta: usize) {
        if delta == 0 {
            return;
        }
        let mut guard = self
            .wave_evidence_signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard.entry(session_id.clone()).or_insert(0) += delta;
    }

    pub fn take_evidence_signal(&self, session_id: &qioqio_core::SessionId) -> usize {
        let mut guard = self
            .wave_evidence_signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(session_id).unwrap_or(0)
    }

    pub async fn record_frontier_result(
        &self,
        store: &dyn BlackboardStore,
        event_log: Option<&dyn EventLog>,
        update: FrontierCellUpdate,
    ) -> CoreResult<FrontierUpdateResult> {
        let strikes = self.config.circuit_breaker_strikes.max(1);
        FrontierMatrix::record_cell_result(store, event_log, update, strikes).await
    }

    pub async fn frontier_summary(&self, store: &dyn BlackboardStore) -> CoreResult<FrontierSummary> {
        FrontierMatrix::summary(store).await
    }

    pub async fn ingest_sink_path(
        &self,
        store: &dyn BlackboardStore,
        sink_path: &Path,
        evidence_event_id: Option<&str>,
        author: &AgentId,
    ) -> CoreResult<FrontierSinkReport> {
        let dim_refs: Vec<&str> = self
            .config
            .default_sink_dimensions
            .iter()
            .map(String::as_str)
            .collect();
        ingest_frontier_sink_delta(
            store,
            sink_path,
            &self.sink_cursors,
            &dim_refs,
            evidence_event_id,
            author,
        )
        .await
    }
}

impl Default for FrontierLedgerPlugin {
    fn default() -> Self {
        Self::new(
            FrontierLedgerConfig::default(),
            Arc::new(qioqio_core::InMemoryBlackboardStore::new()),
        )
    }
}

#[async_trait]
impl StopGateProvider for FrontierLedgerPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    async fn check_stop_gate(&self, ctx: &PluginContext) -> CoreResult<StopDecision> {
        let remaining = FrontierMatrix::high_priority_remaining(ctx.blackboard.as_ref()).await?;
        if remaining.is_empty() {
            return Ok(StopDecision::Allow);
        }
        let preview: Vec<String> = remaining
            .iter()
            .take(5)
            .map(|c| format!("({}, {})", c.surface_key, c.dimension))
            .collect();
        Ok(StopDecision::Block {
            reason: format!(
                "M14 FrontierMatrix has {} confirmed high-priority surface(s) uncovered or reopened: {}",
                remaining.len(),
                preview.join(", ")
            ),
            remaining_high_priority: remaining.len(),
        })
    }
}

#[async_trait]
impl DigestAnchorProvider for FrontierLedgerPlugin {
    fn provider_id(&self) -> &str {
        PLUGIN_ID
    }

    async fn render_digest_anchor(&self, ctx: &PluginContext) -> CoreResult<Option<String>> {
        render_m14_digest_anchor(ctx.blackboard.as_ref()).await
    }
}

#[async_trait]
impl FrontierSinkHandle for FrontierLedgerPlugin {
    async fn ingest_records(
        &self,
        store: &dyn BlackboardStore,
        records: &[BridgeSinkRecord],
        default_dims: &[&str],
        evidence_event_id: Option<&str>,
        author: &AgentId,
    ) -> CoreResult<BridgeSinkReport> {
        M14FrontierSinkHandle
            .ingest_records(store, records, default_dims, evidence_event_id, author)
            .await
    }
}

fn truncate_projection(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}\n... [frontier ledger projection truncated]")
    } else {
        head
    }
}

async fn emit_ledger_mutation(
    ctx: &PluginContext,
    key: String,
    layer: BlackboardLayer,
) -> CoreResult<()> {
    ctx.session
        .append_event(EventEnvelope::new(
            None,
            ctx.agent_id.clone(),
            ctx.executor_kind.clone(),
            EventPayload::BlackboardMutation {
                op: BlackboardOp::Write,
                key,
                layer,
                author: ctx.agent_id.clone(),
            },
        ))
        .await?;
    Ok(())
}

/// Structured tool for recording cell outcomes without free-text notes.
pub struct FrontierRecordResultTool {
    store: Arc<dyn BlackboardStore>,
    strikes: u32,
}

#[async_trait]
impl Tool for FrontierRecordResultTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("surface_key".to_owned(), json!({"type": "string"}));
        params.insert("dimension".to_owned(), json!({"type": "string"}));
        params.insert(
            "outcome".to_owned(),
            json!({"type": "string", "enum": ["verified", "hard_closed", "scoped_tried", "env_error"]}),
        );
        params.insert(
            "scope".to_owned(),
            json!({"type": "string", "description": "Bounded scope fingerprint tested (e.g. 'dict:top100,principal:admin')"}),
        );
        params.insert(
            "evidence_event_id".to_owned(),
            json!({"type": "string", "description": "Execution event or call_id backing this outcome"}),
        );
        params.insert("differential_signal".to_owned(), json!({"type": "boolean"}));
        params.insert("discovered_new_surfaces".to_owned(), json!({"type": "boolean"}));
        params.insert("expandable".to_owned(), json!({"type": "boolean"}));
        ToolSpec::new(
            "frontier_record_result",
            "Record a structured probe outcome on a (surface_key, dimension) cell in M14 FrontierMatrix.",
            params,
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let update = parse_cell_update_args(&args, ctx.agent_id.clone(), None)?;
        let res = FrontierMatrix::record_cell_result(
            self.store.as_ref(),
            None,
            update,
            self.strikes,
        )
        .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?))
    }
}

/// Structured tool for recording strong evidence (`VerifiedFact | InterestingPrimitive | Deliverable`).
pub struct FrontierRecordEvidenceTool {
    store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for FrontierRecordEvidenceTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert(
            "kind".to_owned(),
            json!({"type": "string", "enum": ["verified_fact", "interesting_primitive", "deliverable"]}),
        );
        params.insert("key".to_owned(), json!({"type": "string"}));
        params.insert("target_surface".to_owned(), json!({"type": "string"}));
        params.insert("value".to_owned(), json!({}));
        params.insert(
            "evidence_event_id".to_owned(),
            json!({"type": "string", "description": "Required execution event/call ID proving this evidence"}),
        );
        params.insert(
            "spill_path".to_owned(),
            json!({"type": "string", "description": "Optional M13 .spills/<id> path containing raw evidence"}),
        );
        params.insert(
            "supersedes".to_owned(),
            json!({"type": "array", "items": {"type": "string"}}),
        );
        ToolSpec::new(
            "frontier_record_evidence",
            "Record a verified objective evidence item bound to an execution evidence_event_id (auto-reopens matching ScopedTried cells).",
            params,
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let input = parse_evidence_args(&args, ctx.agent_id.clone())?;
        let outcome = record_evidence(self.store.as_ref(), None, false, input).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&outcome)?))
    }
}

/// Structured tool for registering global cross-probe `ProtocolInvariant` rules (`<= 120` chars, max 10).
pub struct FrontierRegisterInvariantTool {
    store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for FrontierRegisterInvariantTool {
    fn spec(&self) -> ToolSpec {
        let mut params = BTreeMap::new();
        params.insert("key".to_owned(), json!({"type": "string"}));
        params.insert(
            "rule".to_owned(),
            json!({"type": "string", "description": "Concise verified environment/protocol requirement (<= 120 chars)"}),
        );
        params.insert("evidence_event_id".to_owned(), json!({"type": "string"}));
        ToolSpec::new(
            "frontier_register_invariant",
            "Register a verified global ProtocolInvariant (<= 120 chars, max 10) injected into every cold probe slice.",
            params,
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let key = args
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("frontier_register_invariant", "missing string 'key'"))?;
        let rule = args
            .get("rule")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("frontier_register_invariant", "missing string 'rule'"))?;
        let ev = args.get("evidence_event_id").and_then(Value::as_str);
        let inv = register_protocol_invariant(self.store.as_ref(), key, rule, ev, &ctx.agent_id).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&inv)?))
    }
}

fn parse_cell_update_args(
    args: &Value,
    author: AgentId,
    fallback_ev: Option<&str>,
) -> CoreResult<FrontierCellUpdate> {
    let surface_key = args
        .get("surface_key")
        .or_else(|| args.get("uri"))
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("frontier_record_result", "missing 'surface_key'"))?
        .to_owned();
    let dimension = args
        .get("dimension")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("frontier_record_result", "missing 'dimension'"))?
        .to_owned();
    let outcome_raw = args
        .get("outcome")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("frontier_record_result", "missing 'outcome'"))?;
    let outcome = match outcome_raw.trim().to_ascii_lowercase().as_str() {
        "verified" => FrontierUpdateKind::Verified,
        "hard_closed" => FrontierUpdateKind::HardClosed,
        "scoped_tried" => FrontierUpdateKind::ScopedTried,
        "env_error" => FrontierUpdateKind::EnvError,
        other => {
            return Err(CoreError::tool(
                "frontier_record_result",
                format!("invalid outcome '{other}'"),
            ));
        }
    };
    let evidence_event_id = args
        .get("evidence_event_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(fallback_ev)
        .unwrap_or("")
        .to_owned();
    Ok(FrontierCellUpdate {
        surface_key,
        dimension,
        outcome,
        scope: args
            .get("scope")
            .and_then(Value::as_str)
            .map(str::to_owned),
        scope_descriptor: args
            .get("scope_descriptor")
            .and_then(|v| serde_json::from_value::<ScopeDescriptor>(v.clone()).ok()),
        disposition: args
            .get("disposition")
            .and_then(|v| serde_json::from_value::<ProbeDisposition>(v.clone()).ok())
            .unwrap_or(ProbeDisposition::TargetEvaluated),
        evidence_event_id,
        linked_new_facts: args
            .get("linked_new_facts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        differential_signal: args
            .get("differential_signal")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        discovered_new_surfaces: args
            .get("discovered_new_surfaces")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        expandable: args.get("expandable").and_then(Value::as_bool),
        author,
    })
}

fn parse_evidence_args(args: &Value, author: AgentId) -> CoreResult<EvidenceWriteInput> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("frontier_record_evidence", "missing string 'key'"))?
        .to_owned();
    let kind: EvidenceKind = args
        .get("kind")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(EvidenceKind::VerifiedFact);
    let evidence_event_id = args
        .get("evidence_event_id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CoreError::tool(
                "frontier_record_evidence",
                "missing required string 'evidence_event_id'",
            )
        })?
        .to_owned();
    let supersedes = args
        .get("supersedes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let target_surface = args
        .get("target_surface")
        .or_else(|| args.get("target"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let reopen_scope = args
        .get("reopen_scope")
        .and_then(|v| serde_json::from_value::<ReopenScope>(v.clone()).ok())
        .unwrap_or_else(|| {
            if target_surface.is_some() {
                ReopenScope::Target
            } else {
                ReopenScope::None
            }
        });
    Ok(EvidenceWriteInput {
        kind,
        key,
        target_surface,
        value: args.get("value").cloned().unwrap_or(Value::Null),
        evidence_event_id,
        spill_path: args
            .get("spill_path")
            .and_then(Value::as_str)
            .map(str::to_owned),
        supersedes,
        reopen_scope,
        author,
    })
}

#[async_trait]
impl HarnessPlugin for FrontierLedgerPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let s = Arc::clone(&self.fallback_store);
        vec![
            Arc::new(FrontierUpsertTool {
                store: Arc::clone(&s),
            }),
            Arc::new(FrontierRecordResultTool {
                store: Arc::clone(&s),
                strikes: self.config.circuit_breaker_strikes.max(1),
            }),
            Arc::new(FrontierRecordEvidenceTool {
                store: Arc::clone(&s),
            }),
            Arc::new(FrontierRegisterInvariantTool { store: s }),
        ]
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let cells = FrontierMatrix::load_all(ctx.blackboard.as_ref()).await?;
        let invariants = load_protocol_invariants(ctx.blackboard.as_ref()).await?;
        let evidence = load_active_evidence(ctx.blackboard.as_ref()).await?;
        let assets = load_active_assets(ctx.blackboard.as_ref()).await?;
        if cells.is_empty() && invariants.is_empty() && evidence.is_empty() && assets.is_empty() {
            return Ok(HookDecision::Continue);
        }

        let prefix_map = load_prefix_damping_map(ctx.blackboard.as_ref())
            .await
            .unwrap_or_default();
        let mut blocks = vec!["[M14 Objective Frontier Ledger]".to_owned()];

        if let Some(banner) = format_frontier_status_banner(&cells, &prefix_map) {
            blocks.push(banner);
        }
        if !invariants.is_empty() {
            let mut lines = vec!["[Protocol Invariants]".to_owned()];
            for inv in &invariants {
                lines.push(format!("- {}: {}", inv.key, inv.rule));
            }
            blocks.push(lines.join("\n"));
        }
        if !evidence.is_empty() {
            let mut lines = vec!["[Verified Evidence]".to_owned()];
            for rec in evidence.iter().rev().take(16).rev() {
                let spill = rec
                    .spill_path
                    .as_deref()
                    .map(|p| format!(" spill={p}"))
                    .unwrap_or_default();
                let val_s = serde_json::to_string(&rec.value).unwrap_or_else(|_| "null".to_owned());
                lines.push(format!(
                    "- [{}] {} (ev:{}{}): {}",
                    rec.kind.as_str(),
                    rec.key,
                    rec.evidence_event_id,
                    spill,
                    truncate_projection(&val_s, 180)
                ));
            }
            blocks.push(lines.join("\n"));
        }
        if !assets.is_empty() {
            let mut lines = vec!["[Active Asset Leases]".to_owned()];
            for asset in &assets {
                lines.push(format!(
                    "- asset[{}]: {} = {} ({:?})",
                    asset.kind, asset.id, asset.handle, asset.status
                ));
            }
            blocks.push(lines.join("\n"));
        }
        if !cells.is_empty() {
            let mut sorted_cells = cells;
            sorted_cells.sort_by(|a, b| {
                b.effective_priority(&prefix_map)
                    .total_cmp(&a.effective_priority(&prefix_map))
                    .then_with(|| a.surface_key.cmp(&b.surface_key))
                    .then_with(|| a.dimension.cmp(&b.dimension))
            });
            let mut lines = vec!["[Frontier Matrix]".to_owned()];
            for cell in sorted_cells.iter().take(24) {
                lines.push(format_frontier_cell_line(cell, &prefix_map));
            }
            blocks.push(lines.join("\n"));
        }
        let delta = self.take_evidence_signal(&ctx.session_id);
        if delta > 0 {
            blocks.push(format!(
                "[M14 +{delta} verified evidence: run cross-branch synthesis check]"
            ));
        }

        let rendered = truncate_projection(&blocks.join("\n\n"), self.config.max_projection_chars);
        // Append strictly at tail to keep static prefix & KV-cache intact.
        model_ctx.messages.push(ChatMessage::user(rendered));
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        match call.name.as_str() {
            "frontier_upsert" => {
                let records = sink::parse_frontier_upsert_args(&call.arguments)?;
                let dim_refs: Vec<&str> = self
                    .config
                    .default_sink_dimensions
                    .iter()
                    .map(String::as_str)
                    .collect();
                let report = ingest_frontier_records(
                    ctx.blackboard.as_ref(),
                    &records,
                    &dim_refs,
                    Some(call.call_id.as_str()),
                    &ctx.agent_id,
                )
                .await?;
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&report)?))
            }
            "frontier_record_result" => {
                let update = parse_cell_update_args(
                    &call.arguments,
                    ctx.agent_id.clone(),
                    Some(call.call_id.as_str()),
                )?;
                let res = self
                    .record_frontier_result(
                        ctx.blackboard.as_ref(),
                        Some(ctx.event_log.as_ref()),
                        update,
                    )
                    .await?;
                emit_ledger_mutation(ctx, res.cell.cell_key.clone(), BlackboardLayer::Working)
                    .await?;
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?))
            }
            "frontier_record_evidence" => {
                let input = parse_evidence_args(&call.arguments, ctx.agent_id.clone())?;
                let outcome = record_evidence(
                    ctx.blackboard.as_ref(),
                    Some(ctx.event_log.as_ref()),
                    self.config.enforce_evidence_events,
                    input,
                )
                .await?;
                self.record_evidence_signal(&ctx.session_id, 1);
                emit_ledger_mutation(ctx, outcome.storage_key.clone(), BlackboardLayer::Core)
                    .await?;
                emit_m14_ledger_log(
                    ctx.session.as_ref(),
                    &ctx.agent_id,
                    "m14_evidence",
                    format_evidence_log_line(&outcome.record),
                    Vec::new(),
                )
                .await;
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&outcome)?))
            }
            "frontier_register_invariant" => {
                let key = call
                    .arguments
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CoreError::tool("frontier_register_invariant", "missing string 'key'")
                    })?;
                let rule = call
                    .arguments
                    .get("rule")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        CoreError::tool("frontier_register_invariant", "missing string 'rule'")
                    })?;
                let ev = call.arguments.get("evidence_event_id").and_then(Value::as_str);
                let inv = register_protocol_invariant(
                    ctx.blackboard.as_ref(),
                    key,
                    rule,
                    ev,
                    &ctx.agent_id,
                )
                .await?;
                emit_ledger_mutation(
                    ctx,
                    invariant_storage_key(&inv.key),
                    BlackboardLayer::Core,
                )
                .await?;
                emit_m14_ledger_log(
                    ctx.session.as_ref(),
                    &ctx.agent_id,
                    "m14_invariant",
                    format!("+invariant [{}]: {}", inv.key, inv.rule),
                    Vec::new(),
                )
                .await;
                Ok(ToolOutput::ok(serde_json::to_string_pretty(&inv)?))
            }
            _ => {
                let call_id = call.call_id.clone();
                let cmd_hint = call
                    .arguments
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let mut out = next.call(call).await?;
                if self.lease_invalidation_enabled.load(Ordering::Relaxed) {
                    let stale = invalidate_assets_from_tool_output(
                        ctx.blackboard.as_ref(),
                        &cmd_hint,
                        &out.content,
                        None,
                        &ctx.agent_id,
                    )
                    .await?;
                    if !stale.is_empty() {
                        out.metadata
                            .insert("m14_invalidated_assets".to_owned(), json!(stale));
                    }
                }
                if let Some(sink_path) = tool_ctx.env.get(FRONTIER_SINK_ENV_VAR) {
                    let report = self
                        .ingest_sink_path(
                            ctx.blackboard.as_ref(),
                            Path::new(sink_path),
                            Some(call_id.as_str()),
                            &ctx.agent_id,
                        )
                        .await?;
                    if report.cells_created > 0 || report.cells_updated > 0 {
                        out.metadata.insert(
                            "m14_frontier_sink_created".to_owned(),
                            json!(report.cells_created),
                        );
                        out.metadata.insert(
                            "m14_frontier_sink_updated".to_owned(),
                            json!(report.cells_updated),
                        );
                    }
                }
                Ok(out)
            }
        }
    }

    async fn after_agent(
        &self,
        _ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        Ok(())
    }
}
