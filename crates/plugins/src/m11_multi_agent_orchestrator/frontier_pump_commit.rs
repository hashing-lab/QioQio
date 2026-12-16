//! Post-probe verdict commit pipeline (artifact persistence, scoped invariant registration,
//! evidence recording, and cell state update) + `pump_frontier_wave` tool for `M11`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreResult, EventLog, EventPayload, SessionId, SessionState, TokenUsage, Tool,
    ToolContext, ToolOutput, ToolSpec,
};
use serde_json::{Value, json};

use crate::m04_state_blackboard::StateBlackboardPlugin;
use crate::m14_frontier_ledger::FrontierLedgerPlugin;
use crate::m14_frontier_ledger::artifacts::{
    ARTIFACT_KEY_PREFIX, ArtifactCommitRequest, commit_artifact_in_workdir,
};
use crate::m14_frontier_ledger::brief::{
    BoundaryAuthor, CARRIER_BRIEF_KEY_PREFIX, merge_carrier_brief_delta,
};
use crate::m14_frontier_ledger::curation::CURATION_KEY_PREFIX;
use crate::m14_frontier_ledger::governance::{ASSET_LEASE_KEY_PREFIX, load_prefix_damping_map};
use crate::m14_frontier_ledger::lease_host::DetachedLeaseManager;
use crate::m14_frontier_ledger::ledger::{
    EvidenceKind, EvidenceWriteInput, INVARIANT_KEY_PREFIX, MAX_PROTOCOL_INVARIANTS, ReopenScope,
    emit_m14_ledger_log, format_evidence_log_line, record_evidence,
    register_protocol_invariant_scoped,
};
use crate::m14_frontier_ledger::matrix::{
    FrontierCell, FrontierCellState, FrontierCellUpdate, FrontierMatrix, FrontierUpdateKind,
};
use crate::m14_frontier_ledger::policy::{ClosureProofKind, normalize_surface_identity};
use crate::m14_frontier_ledger::provenance::{
    INVOCATION_KEY_PREFIX, ProvenanceConfig, capture_probe_invocations,
};
use crate::m14_frontier_ledger::service_registry::SERVICE_IDENTITY_KEY_PREFIX;
use crate::m14_frontier_ledger::sink::{
    FRONTIER_SINK_ENV_VAR, SinkIngestContext, ingest_frontier_sink_delta_extended,
};

use super::frontier_pump::{FrontierPump, ProbeSliceOutcome};
use super::frontier_pump_gear::SlotGear;
use super::frontier_pump_slice::ProbeVerdict;

/// Loads legacy Core blackboard facts when no structured `M14` `EvidenceRecord`s exist yet.
pub(super) async fn load_fallback_core_facts(blackboard: &dyn BlackboardStore) -> Vec<String> {
    blackboard
        .list(BlackboardQuery {
            layer: Some(BlackboardLayer::Core),
            kind: None,
            prefix: None,
            top_k: 12,
        })
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|e| {
            !e.key.starts_with(ASSET_LEASE_KEY_PREFIX)
                && !e.key.starts_with(INVARIANT_KEY_PREFIX)
                && !e.key.starts_with(ARTIFACT_KEY_PREFIX)
                && !e.key.starts_with(INVOCATION_KEY_PREFIX)
                && !e.key.starts_with(SERVICE_IDENTITY_KEY_PREFIX)
                && !e.key.starts_with(CURATION_KEY_PREFIX)
                && !e.key.starts_with(CARRIER_BRIEF_KEY_PREFIX)
        })
        .take(8)
        .map(|e| {
            let raw = serde_json::to_string(&e.value).unwrap_or_else(|_| "null".to_owned());
            let clipped: String = raw.chars().take(240).collect();
            format!("{}: {}", e.key, clipped)
        })
        .collect()
}

/// Returns `true` if `probe_log` contains at least one non-error `ToolResult` with exit code 0.
pub(super) async fn probe_log_has_zero_exit(probe_log: &dyn EventLog) -> bool {
    probe_log
        .all_events()
        .await
        .unwrap_or_default()
        .iter()
        .any(|ev| match &ev.payload {
            EventPayload::ToolResult { output, .. } => {
                !output.is_error
                    && output
                        .metadata
                        .get("exit_code")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        == 0
            }
            _ => false,
        })
}

/// Flushes any trailing `$QIOQIO_FRONTIER_SINK` bytes before ephemeral `$PWD` cleanup and returns
/// `true` if new cells were created during this flush.
#[allow(clippy::too_many_arguments)]
pub(super) async fn flush_probe_sink_before_cleanup(
    blackboard: &dyn BlackboardStore,
    probe_env: &BTreeMap<String, String>,
    sink_cursors: &StdMutex<HashMap<PathBuf, u64>>,
    default_sink_dims: &[String],
    evidence_event_id: &str,
    probe_agent: &AgentId,
    probe_log: &dyn EventLog,
    artifacts_dir: Option<&Path>,
    worker_cwd: &Path,
    probe_has_zero_exit: bool,
    lease_manager: Option<&DetachedLeaseManager>,
    converge_dims: bool,
    default_target_host: Option<&str>,
) -> bool {
    let Some(sink_path) = probe_env.get(FRONTIER_SINK_ENV_VAR) else {
        return false;
    };
    let dim_refs: Vec<&str> = default_sink_dims.iter().map(String::as_str).collect();
    ingest_frontier_sink_delta_extended(
        blackboard,
        Path::new(sink_path),
        sink_cursors,
        &dim_refs,
        Some(evidence_event_id),
        probe_agent,
        SinkIngestContext {
            event_log: Some(probe_log),
            artifacts_dir,
            work_dir: Some(worker_cwd),
            tool_exit_code: probe_has_zero_exit.then_some(0),
            lease_manager,
            converge_dimensions: converge_dims,
            default_target_host,
        },
    )
    .await
    .is_ok_and(|rep| rep.cells_created > 0)
}

pub(super) struct ProbeCommitContext<'a> {
    pub cell: FrontierCell,
    pub bundled_cells: &'a [FrontierCell],
    pub cell_host: Option<String>,
    pub verdict: ProbeVerdict,
    pub evidence_event_id: String,
    pub probe_has_zero_exit: bool,
    pub sink_discovered: bool,
    pub artifacts_dir: Option<&'a Path>,
    pub worker_cwd: &'a Path,
    pub preexisting_cwd_files: &'a BTreeSet<PathBuf>,
    pub delta_call_ids: &'a HashSet<String>,
    pub probe_log: &'a Arc<dyn EventLog>,
    pub blackboard: &'a Arc<dyn BlackboardStore>,
    pub bb_plugin: Option<&'a StateBlackboardPlugin>,
    pub frontier_ledger: Option<&'a FrontierLedgerPlugin>,
    pub parent_session: Option<&'a Arc<dyn SessionState>>,
    pub parent_session_id: &'a SessionId,
    pub probe_agent: AgentId,
    pub circuit_breaker_strikes: u32,
    pub used_steps: usize,
    pub extensions_granted: u8,
    pub final_gear: SlotGear,
    pub usage: TokenUsage,
}

/// Persists artifacts, scoped invariants, verified evidence, and structured cell outcomes for
/// a completed cold probe into `M14`.
pub(super) async fn commit_probe_verdict(ctx: ProbeCommitContext<'_>) -> CoreResult<ProbeSliceOutcome> {
    let ProbeCommitContext {
        cell,
        bundled_cells,
        cell_host,
        verdict,
        evidence_event_id,
        probe_has_zero_exit,
        sink_discovered,
        artifacts_dir,
        worker_cwd,
        preexisting_cwd_files,
        delta_call_ids,
        probe_log,
        blackboard,
        bb_plugin,
        frontier_ledger,
        parent_session,
        parent_session_id,
        probe_agent,
        circuit_breaker_strikes,
        used_steps,
        extensions_granted,
        final_gear,
        usage,
    } = ctx;

    // 1. Commit any verified verdict artifacts and executed invocation payloads before `$PWD` cleanup.
    if let Some(art_dir) = artifacts_dir {
        let _ = capture_probe_invocations(
            blackboard.as_ref(),
            probe_log.as_ref(),
            art_dir,
            worker_cwd,
            preexisting_cwd_files,
            &cell.surface_key,
            delta_call_ids,
            &probe_agent,
            ProvenanceConfig::default(),
        )
        .await;
        for art in &verdict.new_artifacts {
            if art.source_path.trim().is_empty() {
                continue;
            }
            let raw_p = PathBuf::from(art.source_path.trim());
            let resolved = if raw_p.is_relative() {
                worker_cwd.join(&raw_p)
            } else {
                raw_p
            };
            let _ = commit_artifact_in_workdir(
                blackboard.as_ref(),
                Some(probe_log.as_ref()),
                art_dir,
                Some(worker_cwd),
                ArtifactCommitRequest {
                    kind: art.kind,
                    source_path: resolved,
                    target_host: art.target_host.clone().or_else(|| cell_host.clone()),
                    label: art.label.clone(),
                    evidence_event_id: evidence_event_id.clone(),
                    tool_exit_code: probe_has_zero_exit.then_some(0),
                    supersedes: art.supersedes.clone(),
                    author: probe_agent.clone(),
                },
            )
            .await;
        }
    }

    // 2. Register newly discovered scoped/prioritized ProtocolInvariants.
    let inv_cap = frontier_ledger
        .map(|m14| m14.config().max_protocol_invariants)
        .unwrap_or(MAX_PROTOCOL_INVARIANTS);
    let mut invariants_added = 0usize;
    for inv in &verdict.new_invariants {
        if let Ok(saved) = register_protocol_invariant_scoped(
            blackboard.as_ref(),
            &inv.key,
            &inv.rule,
            inv.effective_scope(),
            inv.priority,
            Some(evidence_event_id.as_str()),
            inv_cap,
            &probe_agent,
        )
        .await
        {
            invariants_added += 1;
            if let Some(parent) = parent_session {
                emit_m14_ledger_log(
                    parent.as_ref(),
                    &probe_agent,
                    "m14_invariant",
                    format!("+invariant [{}]: {}", saved.key, saved.rule),
                    Vec::new(),
                )
                .await;
            }
        }
    }

    // 3. Commit structured EvidenceRecords (and mirrored Core entries for backward compat).
    let mut verified_facts_added = 0usize;
    let mut reopened_cells = 0usize;
    let mut new_fact_keys = Vec::new();
    for fact in &verdict.new_facts {
        if fact.key.trim().is_empty() {
            continue;
        }
        let effective_kind = if fact.kind == EvidenceKind::Deliverable
            && verdict.outcome != FrontierUpdateKind::Verified
        {
            EvidenceKind::VerifiedFact
        } else {
            fact.progress_state.effective_evidence_kind(fact.kind)
        };
        let reopen_scope = if fact.is_credential_or_pivot == Some(true) {
            ReopenScope::CrossSurface
        } else if fact.reopen_scope != ReopenScope::None {
            fact.reopen_scope
        } else if let Some(t) = fact.target.as_deref()
            && normalize_surface_identity(t) != normalize_surface_identity(&cell.surface_key)
        {
            ReopenScope::Target
        } else {
            ReopenScope::None
        };
        let outcome = record_evidence(
            blackboard.as_ref(),
            Some(probe_log.as_ref()),
            false,
            EvidenceWriteInput {
                kind: effective_kind,
                key: fact.key.clone(),
                target_surface: fact.target.clone().or_else(|| Some(cell.surface_key.clone())),
                value: fact.value.clone(),
                evidence_event_id: evidence_event_id.clone(),
                spill_path: fact.spill_path.clone(),
                supersedes: Vec::new(),
                reopen_scope,
                author: probe_agent.clone(),
            },
        )
        .await?;
        if let Some(parent) = parent_session {
            emit_m14_ledger_log(
                parent.as_ref(),
                &probe_agent,
                "m14_evidence",
                format_evidence_log_line(&outcome.record),
                Vec::new(),
            )
            .await;
        }
        let mirror = BlackboardEntry::new(
            fact.key.clone(),
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            fact.value.clone(),
            probe_agent.clone(),
        );
        blackboard.write(mirror).await?;
        verified_facts_added += 1;
        new_fact_keys.push(fact.key.clone());
        reopened_cells += outcome.reopened_cells.len();
    }
    if verified_facts_added > 0 {
        if let Some(m14) = frontier_ledger {
            m14.record_evidence_signal(parent_session_id, verified_facts_added);
        }
        if let Some(plugin) = bb_plugin {
            plugin.record_verified_fact_signal(parent_session_id, verified_facts_added);
        }
    }

    let anti_false_disproof =
        frontier_ledger.is_some_and(FrontierLedgerPlugin::anti_false_disproof_enabled);
    let raw_scope = verdict.scope.filter(|s| !s.trim().is_empty());

    // 3b. Merge optional CarrierBriefDelta into per-carrier working-memory brief.
    if let Some(delta) = &verdict.brief_delta
        && !delta.is_empty()
    {
        let mut stamped = delta.clone();
        if anti_false_disproof {
            stamped.stamp_disproved_boundaries(
                BoundaryAuthor::WorkerScoped,
                raw_scope.as_deref(),
                verdict.untested_gap.as_deref(),
                Some(&evidence_event_id),
            );
        }
        let brief_target = cell_host.as_deref().unwrap_or(&cell.surface_key);
        let _ =
            merge_carrier_brief_delta(blackboard.as_ref(), brief_target, &stamped, &probe_agent)
                .await;
    }

    // 4. Record structured cell outcome in FrontierMatrix (primary + any bundled sibling cells).
    let effective_scope = match verdict.outcome {
        FrontierUpdateKind::ScopedTried => raw_scope
            .clone()
            .or_else(|| Some(cell.dimension.clone())),
        _ => raw_scope.clone(),
    };
    let discovered_any = verdict.discovered_new_surfaces || sink_discovered;
    let update_res = FrontierMatrix::record_cell_result_with_guard(
        blackboard.as_ref(),
        Some(probe_log.as_ref()),
        FrontierCellUpdate {
            surface_key: cell.surface_key.clone(),
            dimension: cell.dimension.clone(),
            outcome: verdict.outcome,
            scope: effective_scope,
            scope_descriptor: verdict.scope_descriptor.clone(),
            disposition: verdict.disposition,
            evidence_event_id: evidence_event_id.clone(),
            linked_new_facts: new_fact_keys.clone(),
            differential_signal: verdict.differential_signal,
            discovered_new_surfaces: discovered_any,
            expandable: verdict.expandable,
            closure_proof: verdict.closure_proof,
            untested_gap: verdict.untested_gap.clone(),
            deviation: verdict.deviation.clone(),
            author: probe_agent.clone(),
        },
        circuit_breaker_strikes,
        anti_false_disproof,
    )
    .await?;

    for sib in bundled_cells {
        let sib_outcome = if anti_false_disproof
            && verdict.outcome == FrontierUpdateKind::HardClosed
            && verdict.closure_proof != ClosureProofKind::StructuralAbsence
        {
            FrontierUpdateKind::ScopedTried
        } else {
            verdict.outcome
        };
        let sib_scope = match sib_outcome {
            FrontierUpdateKind::ScopedTried => raw_scope
                .clone()
                .or_else(|| Some(sib.dimension.clone())),
            _ => raw_scope.clone(),
        };
        let _ = FrontierMatrix::record_cell_result_with_guard(
            blackboard.as_ref(),
            Some(probe_log.as_ref()),
            FrontierCellUpdate {
                surface_key: sib.surface_key.clone(),
                dimension: sib.dimension.clone(),
                outcome: sib_outcome,
                scope: sib_scope,
                scope_descriptor: verdict.scope_descriptor.clone(),
                disposition: verdict.disposition,
                evidence_event_id: evidence_event_id.clone(),
                linked_new_facts: new_fact_keys.clone(),
                differential_signal: verdict.differential_signal,
                discovered_new_surfaces: discovered_any,
                expandable: verdict.expandable,
                closure_proof: verdict.closure_proof,
                untested_gap: verdict.untested_gap.clone(),
                deviation: verdict.deviation.clone(),
                author: probe_agent.clone(),
            },
            circuit_breaker_strikes,
            anti_false_disproof,
        )
        .await;
    }

    let prefix_map = load_prefix_damping_map(blackboard.as_ref())
        .await
        .unwrap_or_default();
    let effective_priority = update_res.cell.effective_priority(&prefix_map);
    let zero_gain_streak = update_res.cell.zero_gain_streak;
    let summary_text = if let Some(adv) = &update_res.duplicate_scope_advisory {
        adv.clone()
    } else {
        verdict.summary
    };
    if let Some(parent) = parent_session {
        let st_name = match &update_res.cell.state {
            FrontierCellState::Uncovered => "uncovered",
            FrontierCellState::InProgress { .. } => "in_progress",
            FrontierCellState::ScopedTried { .. } => "scoped_tried",
            FrontierCellState::Verified { .. } => "verified",
            FrontierCellState::HardClosed { .. } => "hard_closed",
            FrontierCellState::ReopenCandidate { .. } => "reopen_candidate",
            FrontierCellState::EnvError { .. } => "env_error",
        };
        emit_m14_ledger_log(
            parent.as_ref(),
            &AgentId::from_string(update_res.cell.cell_key.clone()),
            "m14_cell",
            format!(
                "({}, {}) -> {} prio={:.3} facts=+{} inv=+{} gear={} ext={} | {}",
                cell.surface_key,
                cell.dimension,
                st_name,
                effective_priority,
                verified_facts_added,
                invariants_added,
                final_gear.as_str(),
                extensions_granted,
                summary_text.chars().take(160).collect::<String>()
            ),
            Vec::new(),
        )
        .await;
    }

    Ok(ProbeSliceOutcome {
        surface_key: cell.surface_key,
        dimension: cell.dimension,
        new_state: update_res.cell.state,
        effective_priority,
        zero_gain_streak,
        evidence_event_id,
        verified_facts_added,
        invariants_added,
        reopened_cells,
        circuit_broken: update_res.cell.circuit_broken,
        rejected_duplicate_scope: update_res.rejected_duplicate_scope,
        rejected_shallow_hard_close: update_res.rejected_shallow_hard_close,
        duplicate_scope_advisory: update_res.duplicate_scope_advisory,
        downgraded_to_env_error: update_res.downgraded_to_env_error,
        used_steps,
        extensions_granted,
        final_gear,
        usage,
        summary: summary_text,
    })
}

/// Tool `pump_frontier_wave(concurrency?, max_steps_per_probe?)` exposed by `M11`.
pub struct PumpFrontierWaveTool {
    pub(crate) pump: FrontierPump,
    pub(crate) fallback_blackboard: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for PumpFrontierWaveTool {
    fn spec(&self) -> ToolSpec {
        let mut schema = BTreeMap::new();
        schema.insert("type".to_owned(), json!("object"));
        schema.insert(
            "properties".to_owned(),
            json!({
                "concurrency": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 8,
                    "description": "Number of top-priority non-mutating frontier slices to pop and probe concurrently (default 3; mutating surfaces serialize automatically)."
                },
                "max_steps_per_probe": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 12,
                    "description": "Hard step ceiling per stateless local probe (default 6)."
                }
            }),
        );
        ToolSpec::new(
            "pump_frontier_wave",
            "Deterministically pops top-K cells from M14 FrontierMatrix, executes bounded stateless cold probes with shared KV-cache prefix, commits verified evidence/outcomes back to M14, and returns a compact wave delta.",
            schema,
        )
        .with_read_only(false)
        .with_tags(vec!["frontier".to_owned(), "multi_agent".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let concurrency = args
            .get("concurrency")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let max_steps = args
            .get("max_steps_per_probe")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let wave = self
            .pump
            .pump_wave(
                Arc::clone(&self.fallback_blackboard),
                &ctx.session_id,
                ctx,
                concurrency,
                max_steps,
                &[],
            )
            .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&wave)?))
    }
}
