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

pub mod alias_overlay;
pub mod artifacts;
pub mod aspect_exhaustion;
pub mod brief;
pub mod carrier;
pub mod coalesce;
pub mod council_scoring;
pub mod curation;
pub mod dimensions;
pub mod governance;
pub mod lease_host;
pub mod ledger;
pub mod matrix;
pub mod policy;
pub mod provenance;
pub mod reachability;
pub mod scheduler;
pub mod service_registry;
pub mod sink;
pub mod tools;
#[cfg(test)]
mod priority_redesign_tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentRunOutcome, BlackboardLayer, BlackboardOp, BlackboardStore, ChatMessage,
    CoreError, CoreResult, Durability, EventEnvelope, EventLog, EventPayload, HarnessPlugin,
    HookDecision, ModelHookContext, PluginContext, PluginMetadata, Tool, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state_bridge::{
    BridgeSinkRecord, BridgeSinkReport, DigestAnchorProvider, FrontierSinkHandle, StopDecision,
    StopGateProvider,
};

pub use alias_overlay::{
    ALIAS_OVERLAY_KEY_PREFIX, SurfaceAliasOverlay, alias_overlay_storage_key,
    is_surface_superseded_by_overlay, load_surface_alias_overlays, normalize_overlay_prefix,
    register_surface_alias_overlay, superseded_prefixes_for_surface, surface_matches_overlay_prefix,
};
pub use artifacts::{
    ARTIFACT_KEY_PREFIX, ARTIFACTS_DIR_ENV_VAR, ArtifactCommitRequest, ArtifactKind,
    ArtifactRecord, ArtifactStatus, artifact_display_name, artifact_matches_ref,
    artifact_storage_key, commit_artifact, commit_artifact_in_workdir, ensure_artifacts_dir,
    load_all_artifacts, load_artifacts, load_artifacts_for_host, normalize_artifact_origin_path,
    resolve_persistent_artifacts_dir, set_artifact_status, set_artifact_status_with_author,
};
pub use aspect_exhaustion::{
    AspectExhaustionReport, DEFAULT_ASPECT_EXHAUSTION_INVOCATIONS, DEFAULT_ASPECT_EXHAUSTION_WAVES,
    ORTHOGONAL_ASPECT_BOOST_BONUS, ORTHOGONAL_ASPECT_BOOST_PRIORITY, ORTHOGONAL_ASPECT_BOOST_TTL,
    evaluate_aspect_exhaustion_for_cell, format_aspect_exhaustion_note,
};
pub use brief::{
    BoundaryAuthor, CARRIER_BRIEF_KEY_PREFIX, CarrierBrief, CarrierBriefDelta,
    CarrierBriefUpdateSpec, DisprovedBoundary, MAX_BRIEF_DISPROVED_BOUNDARIES,
    MAX_BRIEF_ITEM_CHARS, MAX_BRIEF_NEXT_HYPOTHESES, MAX_BRIEF_OBJECTIVE_CHARS,
    MAX_BRIEF_VERIFIED_PREMISES, MAX_CARRIER_BRIEF_CHARS, carrier_brief_storage_key,
    format_carrier_brief_lines, load_all_carrier_briefs, load_carrier_brief,
    merge_carrier_brief_delta, normalize_carrier_brief_key,
};
pub use carrier::{
    ArtifactAliasIndex, BareTokenResolution, CarrierKind, CarrierRoot, CellCarrierBinding,
    LOCAL_LOCATOR_SCHEMES, count_active_carriers_with_provenance, is_ephemeral_or_artifact_dir,
    is_local_locator_scheme, normalize_local_carrier_path, normalize_single_remote_relative_route,
    resolve_bare_remote_surface_token, resolve_carrier_root, resolve_carrier_root_with_mode,
    resolve_cell_carrier, same_carrier_surface, sole_known_remote_host_from,
    strip_local_locator_scheme,
};
pub use coalesce::{DEFAULT_MAX_SHORT_TOKEN_LEN, ShortToken, split_carrier_and_sub_anchor};
pub use council_scoring::{
    COUNCIL_SCOREBOARD_KEY, ConsultantOrigin, CouncilAdjudicationOp, CouncilRoundSeatOutcome,
    CouncilScoreEvent, CouncilScoreboard, CouncilSeatMeta, CouncilSeatScore, CouncilVerdict,
    ORIGIN_CONSULTANT_META_KEY, ScoreStatus, WorkerOutcomeAttribution,
    has_slot_breakthrough_evidence, load_council_scoreboard, mint_attribution_id,
    resolve_consultant_ref, save_council_scoreboard,
};
pub use curation::{
    CURATION_KEY_PREFIX, CurationActor, CurationApplyReport, CurationKind,
    DEFERRED_ALT_ID_PREFIX, DEFAULT_DEEP_REPLAN_DEFERRED_ALTS_LIMIT, DEFAULT_SLICE_CURATION_LIMIT,
    DeferredAlternativeSpec, LedgerCurationRecord, MAX_CURATION_REASON_CHARS,
    MAX_DEFERRED_ALTS_PER_TICK, MAX_MERGED_ALIASES_PER_CELL, MAX_RETAINED_DEFERRED_ALTERNATIVES,
    MAX_SYNTH_TOPOLOGY_EDGES_PER_TICK, MergeCellSpec, ReopenCellSpec, ReprioritizeCellSpec,
    SupersedeEvidenceSpec, UpdateArtifactStatusSpec, UpsertTopologyEdgeSpec, cell_merged_aliases,
    emit_m14_curation_event, format_curation_summary, format_deferred_alternative_line,
    load_curations, load_curations_for_target, load_deferred_alternatives,
    merge_frontier_cells_versioned, record_deferred_alternatives_versioned,
    record_deferred_alternatives_versioned_with_cap, record_retirement_curation,
    reopen_frontier_cells_versioned, reprioritize_frontier_cells_versioned,
    supersede_evidence_versioned, update_artifact_status_versioned,
    upsert_topology_edges_versioned,
};
pub use dimensions::{
    AnalysisAspect, ExplorationDimension, LEDGER_VERSION_KEY, SURFACE_CANONICALIZATION_KEY,
    SurfaceCanonicalizationMode, UPSTREAM_AUTH_BOOST_MIN_PRIORITY, WaitCondition,
    bump_ledger_version, canonicalize_surface_key_exact_document_uri,
    canonicalize_surface_key_structural, canonicalize_surface_key_with_mode,
    current_ledger_version, extract_target_host, hosts_match, is_compatible_surface_dimension,
    is_compatible_surface_dimension_with_mode, is_uuid_segment, load_surface_canonicalization_mode,
    normalize_host_key, select_host_fair_top_k, set_surface_canonicalization_mode,
};
pub use governance::{
    ASSET_LEASE_KEY_PREFIX, AssetLeaseRecord, AssetStatus, ISOMORPHIC_DAMPING_FACTOR,
    ISOMORPHIC_DAMPING_THRESHOLD, PREFIX_DAMPING_KEY_PREFIX, PrefixDampingRecord,
    RetireCellsReport, asset_lease_storage_key, format_synthesis_footer,
    invalidate_assets_from_tool_output, is_entry_stale, load_active_assets,
    load_prefix_damping_map, mark_asset_stale, observe_prefix_response,
    prefix_damping_storage_key, recover_orphaned_in_progress_cells, register_asset_lease,
    register_asset_lease_with_origin, retire_frontier_cells, retire_frontier_cells_scoped,
    retire_frontier_cells_versioned, retire_frontier_cells_versioned_with_guard,
    supersede_entries,
};
pub use lease_host::{
    AssetLeaseKind, DEFAULT_LEASE_HEALTH_CHECK_TIMEOUT_MS, DetachedLeaseManager,
    DetachedLeaseSpec, LeaseHealth, check_lease_liveness, is_pid_alive, load_live_verified_assets,
};
pub use ledger::{
    EVIDENCE_KEY_PREFIX, EvidenceKind, EvidenceProgressState, EvidenceProvenance, EvidenceRecord,
    EvidenceWriteInput, EvidenceWriteOutcome, INVARIANT_KEY_PREFIX, InvariantPriority,
    InvariantScope, MAX_PROTOCOL_INVARIANT_CHARS, MAX_PROTOCOL_INVARIANTS, ProtocolInvariant,
    ReopenScope, canonical_deliverable_fingerprint, count_externally_verified_deliverables,
    count_interesting_primitives, count_verified_deliverables, emit_m14_ledger_log,
    evidence_storage_key, format_evidence_log_line, format_frontier_cell_line,
    format_frontier_status_banner, invariant_storage_key, load_active_evidence,
    load_protocol_invariants, record_evidence, record_evidence_with_provenance,
    register_protocol_invariant, register_protocol_invariant_scoped, render_m14_digest_anchor,
    retire_protocol_invariant,
};
pub use matrix::{
    DECOY_FLOOR, DEFAULT_CIRCUIT_BREAKER_STRIKES, DEFAULT_MAX_ENV_ERROR_RETRIES, DEFAULT_PRIORITY,
    FRONTIER_CELL_PREFIX, FrontierCell, FrontierCellState, FrontierCellUpdate, FrontierMatrix,
    FrontierSummary, FrontierTrust, FrontierUpdateKind, FrontierUpdateResult, HANDOFF_META_KEY,
    INFERRED_PRIORITY, SEALED_DELIVERABLE_META_KEY, SliceHandoff, derive_path_prefix,
    frontier_cell_key, frontier_cell_key_with_mode, is_shallow_syntax_or_gateway_error,
    load_frontier_summary,
};
pub use policy::{
    BoostReason, ClosureOrigin, ClosureProofKind, DispatchTier, ENV_ERROR_DECAY_BASE,
    EXPONENTIAL_DECAY_BASE, FrontierScoringContext, FrontierWavePhase, MAX_CAUSAL_BONUS,
    MAX_CELL_REOPENS, MAX_EFFECTIVE_PRIORITY, MAX_PREREQ_LEASE_BONUS, MIN_DECAYED_PRIORITY,
    PREREQ_BOOST_TTL_VERSIONS, Phase1DispatchTier, PriorityBoostLease, PriorityBreakdown,
    PriorityTier, ProbeDisposition, QUEUE_SNAPSHOT_KEY, QueuePrioritySnapshot,
    REOPEN_PRIORITY_BONUS, ScopeDescriptor, ScopeDigest, ScopeDuplicateCheck, TriedScopeRecord,
    canonicalize_surface_key, cell_tried_scope_keys, check_duplicate_scope,
    compute_effective_priority, compute_effective_priority_with_context,
    compute_priority_breakdown_with_context, dispatch_tier_with_context,
    env_error_backoff_multiplier, exponential_backoff_multiplier, fnv1a_64,
    has_active_differential_signal, is_bounded_subset_scope, is_expandable_scoped_cell,
    is_mutating_frontier_cell, normalize_surface_identity, phase1_dispatch_tier,
    rank_frontier_queue, rank_frontier_queue_with_context, rank_frontier_queue_with_options,
    upsert_boost_lease,
};
pub use provenance::{
    DEFAULT_MAX_INVOCATIONS_PER_SURFACE, DEFAULT_MAX_PAYLOAD_BYTES,
    DEFAULT_MIN_INLINE_PAYLOAD_BYTES, DEFAULT_OUTPUT_HEAD_CHARS, EventSliceRef,
    INVOCATION_KEY_PREFIX, PriorInvocationRecord, ProvenanceConfig, capture_probe_invocations,
    load_prior_invocations_for_carrier, load_prior_invocations_for_surface, sha256_hex,
    snapshot_existing_files,
};
pub use reachability::{
    ACCESS_EDGE_KEY_PREFIX, AccessEdge, AccessPath, ChannelFidelity, EdgeStatus,
    MAX_ACCESS_PATH_HOPS, MAX_EDGE_CONSTRAINTS, ORIGIN_ENTITY_ID, access_edge_storage_key,
    compute_access_edge_id, compute_reachability_bottleneck_hosts,
    derive_and_upsert_edge_from_lease, format_compact_topology_summary, is_loopback_host,
    load_access_edges, mark_edges_stale_for_lease, normalize_entity_ref, resolve_best_access_path,
    upsert_access_edge,
};
pub use scheduler::{
    ClaimedPoolCell, DEFAULT_ORIGIN_HOST_KEY, LOCAL_CARRIER_HOST_KEY,
    MAX_CONCURRENT_SLOTS_PER_LOCAL_CARRIER, boost_deep_replan_surfaces,
    boost_upstream_privilege_cells,
    boost_upstream_privilege_cells_for_waiter, boost_upstream_reachability_cells_for_waiter,
    cell_carrier_key, cell_host_lock_key, claim_next_pool_cell,
    claim_next_pool_cell_with_carriers, claim_next_pool_cell_with_dimensions,
    count_active_carriers, count_active_carriers_for_phase,
    count_ready_distinct_non_mutating_aspects,
    is_local_cohesive_carrier, is_relative_service_route, link_evidence_to_matching_cells,
    pop_fair_wave_batch, refresh_reachability_bottleneck_boosts, unlock_waiting_cells_on_evidence,
    unlock_waiting_cells_on_lease,
};
pub use service_registry::{
    ENVIRONMENT_EPOCH_KEY, EndpointMutability, EntityAlias, EntityKind, ObservedServiceEndpoint,
    SERVICE_IDENTITY_KEY_PREFIX, ServiceFingerprint, ServiceIdentityRecord, ServiceRebindReport,
    VolatileFenceReport, apply_volatile_binding_fence, archive_vanished_volatile_cells,
    check_and_update_environment_epoch, invalidate_ephemeral_leases_on_resume,
    load_environment_epoch, load_service_identities, match_and_rebind_rotated_services,
    rebind_service_endpoint, rebind_service_endpoints_batch, register_service_identity,
    release_rebind_fence_for_host, resolve_service_entity_key, service_identity_storage_key,
};
pub use sink::{
    DEFAULT_SINK_DIMENSIONS, FRONTIER_SINK_ENV_VAR, FrontierSinkRecord, FrontierSinkReport,
    FrontierUpsertTool, M14FrontierSinkHandle, MAX_SINK_RECORDS_PER_CALL, SinkAliasOverlayLine,
    SinkArtifactLine, SinkEvidenceLine, SinkIngestContext, SinkLeaseLine, SinkRecordKind,
    SinkServiceIdentityLine, ingest_frontier_records, ingest_frontier_records_with_mode,
    ingest_frontier_sink_delta, ingest_frontier_sink_delta_extended,
};
pub use tools::{
    FrontierRecordEvidenceTool, FrontierRecordResultTool, FrontierRegisterInvariantTool,
};
use tools::{
    parse_cell_update_args, parse_evidence_args_with_provenance, parse_invariant_priority,
    parse_invariant_scope,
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

fn default_max_protocol_invariants() -> usize {
    MAX_PROTOCOL_INVARIANTS
}

fn default_evidence_clip_chars() -> usize {
    480
}

fn default_lease_health_check_timeout_ms() -> u64 {
    DEFAULT_LEASE_HEALTH_CHECK_TIMEOUT_MS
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
    #[serde(default = "default_max_protocol_invariants")]
    pub max_protocol_invariants: usize,
    #[serde(default = "default_evidence_clip_chars")]
    pub evidence_clip_chars: usize,
    #[serde(default = "default_lease_health_check_timeout_ms")]
    pub lease_health_check_timeout_ms: u64,
    #[serde(default = "default_true")]
    pub enable_dimension_convergence: bool,
    #[serde(default = "default_true")]
    pub enable_anti_false_disproof: bool,
    #[serde(default)]
    pub surface_canonicalization: SurfaceCanonicalizationMode,
    #[serde(default)]
    pub enable_provenance_schema: bool,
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
            max_protocol_invariants: default_max_protocol_invariants(),
            evidence_clip_chars: default_evidence_clip_chars(),
            lease_health_check_timeout_ms: default_lease_health_check_timeout_ms(),
            enable_dimension_convergence: true,
            enable_anti_false_disproof: true,
            surface_canonicalization: SurfaceCanonicalizationMode::default(),
            enable_provenance_schema: false,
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

    pub fn anti_false_disproof_enabled(&self) -> bool {
        self.config.enable_anti_false_disproof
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

    pub fn sink_cursors(&self) -> Arc<StdMutex<HashMap<PathBuf, u64>>> {
        Arc::clone(&self.sink_cursors)
    }

    pub async fn ingest_sink_path_extended(
        &self,
        store: &dyn BlackboardStore,
        sink_path: &Path,
        evidence_event_id: Option<&str>,
        author: &AgentId,
        ingest_ctx: SinkIngestContext<'_>,
    ) -> CoreResult<FrontierSinkReport> {
        let dim_refs: Vec<&str> = self
            .config
            .default_sink_dimensions
            .iter()
            .map(String::as_str)
            .collect();
        ingest_frontier_sink_delta_extended(
            store,
            sink_path,
            &self.sink_cursors,
            &dim_refs,
            evidence_event_id,
            author,
            ingest_ctx,
        )
        .await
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
        if !remaining.is_empty() {
            let preview: Vec<String> = remaining
                .iter()
                .take(5)
                .map(|c| format!("({}, {})", c.surface_key, c.dimension))
                .collect();
            return Ok(StopDecision::Block {
                reason: format!(
                    "M14 FrontierMatrix has {} confirmed high-priority surface(s) uncovered or reopened: {}",
                    remaining.len(),
                    preview.join(", ")
                ),
                remaining_high_priority: remaining.len(),
            });
        }
        let summary = FrontierMatrix::summary(ctx.blackboard.as_ref()).await?;
        if summary.waiting_prerequisite > 0
            && (summary.expandable_scoped_tried > 0
                || summary.uncovered > 0
                || summary.reopen_candidates > 0)
        {
            return Ok(StopDecision::Block {
                reason: format!(
                    "M14 FrontierMatrix has {} cell(s) waiting on prerequisites while {} upstream dispatchable/expandable cell(s) remain",
                    summary.waiting_prerequisite,
                    summary.uncovered + summary.reopen_candidates + summary.expandable_scoped_tried
                ),
                remaining_high_priority: summary.waiting_prerequisite,
            });
        }
        Ok(StopDecision::Allow)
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
                surface_canonicalization: self.config.surface_canonicalization,
            }),
            Arc::new(FrontierRecordResultTool {
                store: Arc::clone(&s),
                strikes: self.config.circuit_breaker_strikes.max(1),
                surface_canonicalization: self.config.surface_canonicalization,
            }),
            Arc::new(FrontierRecordEvidenceTool {
                store: Arc::clone(&s),
                enable_provenance_schema: self.config.enable_provenance_schema,
            }),
            Arc::new(FrontierRegisterInvariantTool {
                store: s,
                max_invariants: self.config.max_protocol_invariants.max(1),
            }),
        ]
    }

    async fn before_agent(
        &self,
        ctx: &PluginContext,
        _start_ctx: &mut qioqio_core::AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if self.config.surface_canonicalization != SurfaceCanonicalizationMode::EndpointStructural {
            set_surface_canonicalization_mode(
                ctx.blackboard.as_ref(),
                self.config.surface_canonicalization,
                &ctx.agent_id,
            )
            .await?;
        }
        Ok(HookDecision::Continue)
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
            let now = chrono::Utc::now();
            let mut lines = vec!["[Active Asset Leases]".to_owned()];
            for asset in &assets {
                let expiry = asset
                    .expiration_status_label_at(now)
                    .map(|lbl| format!(" {lbl}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "- asset[{}]: {} = {} ({:?}){expiry}",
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
                if self.config.surface_canonicalization
                    != SurfaceCanonicalizationMode::EndpointStructural
                {
                    set_surface_canonicalization_mode(
                        ctx.blackboard.as_ref(),
                        self.config.surface_canonicalization,
                        &ctx.agent_id,
                    )
                    .await?;
                }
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
                if self.config.surface_canonicalization
                    != SurfaceCanonicalizationMode::EndpointStructural
                {
                    set_surface_canonicalization_mode(
                        ctx.blackboard.as_ref(),
                        self.config.surface_canonicalization,
                        &ctx.agent_id,
                    )
                    .await?;
                }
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
                let (input, provenance) =
                    parse_evidence_args_with_provenance(&call.arguments, ctx.agent_id.clone())?;
                let outcome = record_evidence_with_provenance(
                    ctx.blackboard.as_ref(),
                    Some(ctx.event_log.as_ref()),
                    self.config.enforce_evidence_events,
                    input,
                    provenance,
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
                let scope = parse_invariant_scope(&call.arguments);
                let priority = parse_invariant_priority(&call.arguments);
                let inv = register_protocol_invariant_scoped(
                    ctx.blackboard.as_ref(),
                    key,
                    rule,
                    scope,
                    priority,
                    ev,
                    self.config.max_protocol_invariants,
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
                    let artifacts_dir = tool_ctx
                        .env
                        .get(ARTIFACTS_DIR_ENV_VAR)
                        .map(PathBuf::from);
                    let exit_code = out
                        .metadata
                        .get("exit_code")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok())
                        .or_else(|| (!out.is_error).then_some(0));
                    let report = self
                        .ingest_sink_path_extended(
                            ctx.blackboard.as_ref(),
                            Path::new(sink_path),
                            Some(call_id.as_str()),
                            &ctx.agent_id,
                            SinkIngestContext {
                                event_log: Some(ctx.event_log.as_ref()),
                                artifacts_dir: artifacts_dir.as_deref(),
                                work_dir: Some(&tool_ctx.work_dir),
                                tool_exit_code: exit_code,
                                lease_manager: None,
                                converge_dimensions: self.config.enable_dimension_convergence,
                                default_target_host: None,
                            },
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
