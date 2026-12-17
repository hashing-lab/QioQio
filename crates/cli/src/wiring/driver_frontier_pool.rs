//! Continuous work-stealing `JoinSet` pool, per-host write locking, and non-blocking
//! single-flight background `Synthesizer` with optimistic `snapshot_version` merge guards
//! for [`FrontierDriver`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use qioqio_core::{
    AgentId, EventEnvelope, EventPayload, ExecutionContext, ExecutorKind, ReasoningEffort,
    RunTermination, TokenUsage, ToolContext,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    FocusSteeringRegistry, FrontierWaveOptions, ProbeSliceOutcome, SlotGear, SteeringReason,
    resolve_shared_workspace_dir,
};
use tokio::sync::Semaphore;
use qioqio_plugins::m14_frontier_ledger::{
    ARTIFACTS_DIR_ENV_VAR, AnalysisAspect, BoundaryAuthor, ClosureProofKind, ConsultantOrigin,
    CurationKind, DEFAULT_DEEP_REPLAN_DEFERRED_ALTS_LIMIT, FrontierCellState, FrontierMatrix,
    FrontierSinkRecord, FrontierTrust, FrontierWavePhase, MAX_DEFERRED_ALTS_PER_TICK,
    ORIGIN_CONSULTANT_META_KEY, PriorityTier, QUEUE_SNAPSHOT_KEY, QueuePrioritySnapshot,
    WorkerOutcomeAttribution, claim_next_pool_cell_with_dimensions, count_active_carriers,
    count_interesting_primitives, count_ready_distinct_non_mutating_aspects,
    current_ledger_version, emit_m14_curation_event, emit_m14_ledger_log,
    evaluate_aspect_exhaustion_for_cell, extract_target_host, frontier_cell_key,
    has_slot_breakthrough_evidence, ingest_frontier_records, load_access_edges, load_active_assets,
    load_active_evidence, load_all_artifacts, load_all_carrier_briefs, load_artifacts,
    load_council_scoreboard, load_deferred_alternatives, load_protocol_invariants,
    merge_carrier_brief_delta, merge_frontier_cells_versioned, normalize_host_key,
    normalize_single_remote_relative_route, record_deferred_alternatives_versioned,
    record_retirement_curation, refresh_reachability_bottleneck_boosts,
    register_protocol_invariant_scoped, register_surface_alias_overlay,
    reopen_frontier_cells_versioned, reprioritize_frontier_cells_versioned, resolve_consultant_ref,
    retire_frontier_cells_versioned_with_guard, retire_protocol_invariant, save_council_scoreboard,
    supersede_evidence_versioned, update_artifact_status_versioned, upsert_topology_edges_versioned,
};
use serde_json::json;
use tokio::task::{JoinHandle, JoinSet};

use super::driver_frontier::{FrontierDriver, FrontierDriverTelemetry};
use super::driver_frontier_ast_telemetry::{
    compute_script_diversity_report, inject_diversity_telemetry_into_synth_prompt,
};
use super::driver_frontier_council::{
    CouncilCallParams, CouncilRoundReport, inject_council_opinions_into_synth_prompt,
    run_deep_replan_council,
};
use super::driver_frontier_helpers::{
    DEFAULT_SYNTH_SPILL_PEEK_CHARS, DEFAULT_SYNTH_SPILL_PEEK_FILES,
    MAX_SYNTH_BRIEF_UPDATES_PER_TICK, MAX_SYNTH_REOPENS_PER_TICK, SynthCallParams,
    SynthesizerDirective, SynthesizerGear, SynthesizerPromptLimits,
    complete_synthesizer_with_repair, effective_synth_slice_cap, is_harness_internal_scratch_uri,
    load_bounded_spill_excerpts, render_synthesizer_prompt_with_deferred,
    resolve_relative_surface_uri, resolve_single_goal_origin, resolve_sole_ledger_remote_origin,
};
use super::driver_frontier_seed::stamp_local_surface_origin_host;
use super::timeout_scale::effective_synth_timeout_ms;

struct CompletedWorkerSlot {
    slot_seq: usize,
    phase: FrontierWavePhase,
    host_key: String,
    carrier_key: String,
    surface_norm: String,
    canonical_dimension: String,
    is_mutating: bool,
    annealing: bool,
    pre_total_cells: usize,
    slot_started: Instant,
    pre_ledger_version: u64,
    pre_breakthrough_version: u64,
    origin_consultants: Vec<ConsultantOrigin>,
    outcome: ProbeSliceOutcome,
}

#[derive(Clone, Copy, Debug, Default)]
struct SynthBudgetHorizon {
    remaining_budget_pct: Option<u8>,
    remaining_wall_secs: Option<u64>,
    annealing: bool,
}

struct BackgroundSynthOutput {
    trigger_reason: String,
    gear: SynthesizerGear,
    snapshot_version: u64,
    slice_cap: usize,
    council_round: Option<CouncilRoundReport>,
    result: Result<(TokenUsage, SynthesizerDirective, String)>,
}

/// Determines whether a Synthesizer `goal_complete: true` directive may terminate the pool early.
///
/// When `target_flags > 0`, counted deliverable goals MUST be externally/verified satisfied —
/// exhausting currently known high-priority cells cannot bypass missing deliverables.
/// When `target_flags == 0` (open-ended tasks), completing all high-priority cells suffices.
#[inline]
pub(super) fn should_accept_goal_complete(
    target_flags: usize,
    target_goal_satisfied: bool,
    high_priority_remaining: usize,
) -> bool {
    if target_flags > 0 {
        target_goal_satisfied
    } else {
        high_priority_remaining == 0
    }
}

/// Determines whether an empty-frontier `DeepReplan` rescue synthesis should run.
///
/// For counted goals (`unmet_goal == true`), tracks dedicated empty-frontier rescue counts
/// independently of routine incremental synthesizer invocations so multi-deliverable rounds
/// still get a `DeepReplan` pass even after several incremental waves.
#[inline]
pub(super) fn should_run_exhausted_final_synthesis(
    unmet_goal: bool,
    ev_count: usize,
    total_synth_invocations: usize,
    consecutive_exhausted_synths: u32,
    total_exhausted_synths: u32,
) -> bool {
    if unmet_goal {
        consecutive_exhausted_synths < 2 && total_exhausted_synths < 4
    } else {
        ev_count > 0 && total_synth_invocations < 1 && total_exhausted_synths < 1
    }
}

pub(super) struct PoolExecutionSummary {
    pub termination: RunTermination,
    pub goal_reached: bool,
    pub last_synth_summary: Option<String>,
}

/// Computes effective pool concurrency: caps at `1` active Focus slot when `single_carrier_focus`
/// is enabled and `active_carriers <= 1` on cold Phase 1 (preventing parallel cold slots from
/// contending over a single carrier/endpoint), restoring full `base_capacity` as soon as `>= 2`
/// independent carriers exist.
#[cfg(test)]
pub(crate) fn effective_pool_concurrency(
    base_capacity: usize,
    active_carriers: usize,
    single_carrier_focus: bool,
) -> usize {
    effective_pool_concurrency_for_state(
        base_capacity,
        active_carriers,
        single_carrier_focus,
        false,
        0,
    )
}

/// Extended concurrency computation that unlocks orthogonal dual-slot (`base_capacity.min(2)`) on
/// a single carrier when `is_resumed_or_post_plateau` AND `base_capacity >= 2` AND there are
/// `>= 2` ready non-mutating cells with distinct canonical [`AnalysisAspect`]s.
pub(crate) fn effective_pool_concurrency_for_state(
    base_capacity: usize,
    active_carriers: usize,
    single_carrier_focus: bool,
    is_resumed_or_post_plateau: bool,
    ready_distinct_non_mutating_aspects: usize,
) -> usize {
    let base = base_capacity.max(1);
    if single_carrier_focus && active_carriers <= 1 {
        if is_resumed_or_post_plateau && base >= 2 && ready_distinct_non_mutating_aspects >= 2 {
            base.min(2)
        } else {
            1
        }
    } else {
        base
    }
}

/// Runs the continuous `JoinSet` work-stealing pool + non-blocking single-flight background
/// `Synthesizer` loop for [`FrontierDriver`].
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_continuous_frontier_pool(
    driver: &FrontierDriver,
    goal_prompt: &str,
    base_ctx: &ExecutionContext,
    tool_ctx: &ToolContext,
    iron_rules: &[String],
    is_resumed_session: bool,
    started: Instant,
    telemetry: &mut FrontierDriverTelemetry,
    total_usage: &mut TokenUsage,
    total_steps: &mut usize,
) -> Result<PoolExecutionSummary> {
    let capacity = driver.config().concurrency.max(1);
    let max_dispatches = driver
        .config()
        .max_waves
        .saturating_mul(capacity)
        .max(driver.config().max_waves);
    let use_background_synth = driver.config().async_synthesizer && capacity > 1;
    let mission_context: Option<Arc<str>> =
        (!goal_prompt.trim().is_empty()).then(|| Arc::<str>::from(goal_prompt));

    let mut in_flight: JoinSet<Result<CompletedWorkerSlot>> = JoinSet::new();
    let mut locked_mutating_hosts: HashSet<String> = HashSet::new();
    let mut in_flight_host_counts: HashMap<String, usize> = HashMap::new();
    let mut in_flight_carrier_counts: HashMap<String, usize> = HashMap::new();
    let mut in_flight_surfaces: HashSet<String> = HashSet::new();
    let mut in_flight_dimension_counts: HashMap<String, usize> = HashMap::new();
    let mut in_flight_slot_labels: BTreeMap<usize, String> = BTreeMap::new();
    let mut in_flight_phase1: usize = 0;
    let mut deep_replan_triggered: bool = false;
    let resumed_with_prior_probes = is_resumed_session
        && FrontierMatrix::summary(base_ctx.blackboard.as_ref())
            .await
            .is_ok_and(|s| s.covered > 0 || s.reopen_candidates > 0 || s.env_error > 0);
    // Reserve at least 1 breadth-probe lane when concurrency > 1 so escalating Focus slots
    // cannot starve unrelated hosts in multi-node campaigns.
    let focus_permits = if capacity > 1 {
        capacity.saturating_sub(1).max(1)
    } else {
        1
    };
    let focus_limiter = Arc::new(Semaphore::new(focus_permits));
    let steering_registry = Arc::new(FocusSteeringRegistry::new());

    let mut active_synth: Option<JoinHandle<BackgroundSynthOutput>> = None;
    let mut last_synthesized_version: u64 = 0;
    let mut dispatches_total: usize = 0;
    let mut completions_total: usize = 0;
    let mut zero_gain_completions: u32 = 0;
    let mut last_synthesized_primitives: usize = 0;
    let mut last_synth_completion: usize = 0;
    let mut consecutive_incremental_synths: u32 =
        load_persisted_incremental_synths(base_ctx.blackboard.as_ref()).await;
    let mut last_synth_summary: Option<String> = None;
    let mut consecutive_exhausted_synths: u32 = 0;
    let mut total_exhausted_synths: u32 = 0;
    let mut termination = RunTermination::Completed;
    let mut goal_reached = false;

    // On a resumed multi-round session, immediately run an opening `DeepReplan` (with AST
    // diversity telemetry + Multi-Model Council when configured) BEFORE Slot #1 claims any stale
    // pre-resume cell, whenever council consultants are active or `QIOQIO_RESUME_DEEP_REPLAN=1`.
    let resume_deep_replan_env = std::env::var("QIOQIO_RESUME_DEEP_REPLAN")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"));
    if is_resumed_session
        && (!driver.council_consultants().is_empty() || resume_deep_replan_env)
        && !driver.is_target_goal_satisfied(base_ctx).await?
    {
        deep_replan_triggered = true;
        let rem_pct =
            driver.remaining_budget_pct(*total_steps, total_usage.total(), started.elapsed());
        let budget_horizon = SynthBudgetHorizon {
            remaining_budget_pct: Some(rem_pct),
            remaining_wall_secs: driver.remaining_wall_secs(started.elapsed()),
            annealing: rem_pct < driver.config().anneal_budget_remaining_pct,
        };
        let synth_out = run_synthesizer_snapshot(
            driver,
            goal_prompt,
            base_ctx,
            "resume_round_deep_replan",
            last_synthesized_version,
            consecutive_incremental_synths,
            budget_horizon,
        )
        .await;
        let _ = handle_synth_output(
            driver,
            goal_prompt,
            base_ctx,
            &steering_registry,
            synth_out,
            telemetry,
            total_usage,
            total_steps,
            &mut last_synthesized_version,
            &mut consecutive_incremental_synths,
            &mut last_synth_summary,
            &mut goal_reached,
        )
        .await?;
    }

    loop {
        if goal_reached {
            break;
        }
        if base_ctx
            .cancel_rx
            .as_ref()
            .is_some_and(|rx| *rx.borrow())
        {
            termination = RunTermination::Cancelled;
            break;
        }

        // Collect finished background Synthesizer immediately without stalling workers.
        if active_synth.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(handle) = active_synth.take()
            && let Ok(synth_out) = handle.await
        {
            if synth_out.gear == SynthesizerGear::DeepReplan {
                deep_replan_triggered = true;
            }
            if handle_synth_output(
                driver,
                goal_prompt,
                base_ctx,
                &steering_registry,
                synth_out,
                telemetry,
                total_usage,
                total_steps,
                &mut last_synthesized_version,
                &mut consecutive_incremental_synths,
                &mut last_synth_summary,
                &mut goal_reached,
            )
            .await?
            {
                break;
            }
        }

        let remaining_pct =
            driver.remaining_budget_pct(*total_steps, total_usage.total(), started.elapsed());
        let hard_exhausted =
            driver.is_hard_budget_exhausted(*total_steps, total_usage.total(), started.elapsed());
        let has_slot_wall_budget = driver.has_useful_slot_wall_budget(started.elapsed());
        let wall_tail_stop = completions_total > 0 && in_flight.is_empty() && !has_slot_wall_budget;
        if hard_exhausted || (remaining_pct == 0 && in_flight.is_empty()) || wall_tail_stop {
            if let Some(handle) = active_synth.take() {
                if let Ok(synth_out) = handle.await {
                    let _ = handle_synth_output(
                        driver, goal_prompt, base_ctx, &steering_registry, synth_out, telemetry,
                        total_usage, total_steps, &mut last_synthesized_version,
                        &mut consecutive_incremental_synths, &mut last_synth_summary,
                        &mut goal_reached,
                    )
                    .await;
                }
            } else if completions_total > 0 && !goal_reached {
                let cur_ver = current_ledger_version(base_ctx.blackboard.as_ref()).await.unwrap_or(0);
                if telemetry.synthesizer_invocations == 0 || cur_ver > last_synthesized_version {
                    let budget_horizon = SynthBudgetHorizon {
                        remaining_budget_pct: Some(remaining_pct),
                        remaining_wall_secs: driver.remaining_wall_secs(started.elapsed()),
                        annealing: remaining_pct < driver.config().anneal_budget_remaining_pct,
                    };
                    let synth_out = run_synthesizer_snapshot(
                        driver, goal_prompt, base_ctx, "budget_exhausted_final_curation",
                        last_synthesized_version, consecutive_incremental_synths, budget_horizon,
                    )
                    .await;
                    let _ = handle_synth_output(
                        driver, goal_prompt, base_ctx, &steering_registry, synth_out, telemetry,
                        total_usage, total_steps, &mut last_synthesized_version,
                        &mut consecutive_incremental_synths, &mut last_synth_summary,
                        &mut goal_reached,
                    )
                    .await;
                }
            }
            if !goal_reached {
                termination = RunTermination::BudgetExceeded {
                    reason: "frontier driver budget exhausted".to_owned(),
                };
            }
            break;
        }

        let annealing = remaining_pct < driver.config().anneal_budget_remaining_pct;
        if annealing {
            telemetry.annealing_activated = true;
        }

        // Refill free worker slots immediately up to `effective_capacity` (converging to 1
        // dedicated Focus slot when `active_carriers <= 1` so parallel cold workers never contend
        // on the same single carrier, and restoring full `K` once >= 2 independent carriers exist).
        let single_carrier_focus_enabled = driver.config().single_carrier_auto_focus
            && driver
                .pump()
                .pump_config()
                .focus_escalation
                .single_carrier_auto_focus;
        let active_carriers_for_cap = if in_flight_phase1 > 0 {
            count_active_carriers(base_ctx.blackboard.as_ref(), FrontierWavePhase::BreadthFirst)
                .await
                .unwrap_or(1)
        } else {
            let p1 = count_active_carriers(
                base_ctx.blackboard.as_ref(),
                FrontierWavePhase::BreadthFirst,
            )
            .await
            .unwrap_or(0);
            if p1 > 0 {
                p1
            } else {
                count_active_carriers(
                    base_ctx.blackboard.as_ref(),
                    FrontierWavePhase::DeepeningRecall,
                )
                .await
                .unwrap_or(1)
            }
        };
        let adapted_capacity = driver
            .rate_limit_tracker()
            .map_or(capacity, |t| t.adaptive_concurrency(capacity));
        let is_resumed_or_post_plateau = resumed_with_prior_probes || deep_replan_triggered;
        let ready_distinct_non_mutating_aspects = if single_carrier_focus_enabled
            && active_carriers_for_cap <= 1
            && is_resumed_or_post_plateau
            && adapted_capacity >= 2
        {
            let active_dimensions: HashSet<String> =
                in_flight_dimension_counts.keys().cloned().collect();
            count_ready_distinct_non_mutating_aspects(
                base_ctx.blackboard.as_ref(),
                annealing,
                in_flight_phase1 > 0,
                &active_dimensions,
            )
            .await
            .unwrap_or(0)
        } else {
            0
        };
        let effective_capacity = effective_pool_concurrency_for_state(
            adapted_capacity,
            active_carriers_for_cap,
            single_carrier_focus_enabled,
            is_resumed_or_post_plateau,
            ready_distinct_non_mutating_aspects,
        );
        let orthogonal_dual_slot = single_carrier_focus_enabled
            && active_carriers_for_cap <= 1
            && effective_capacity >= 2;
        let allow_new_dispatch = completions_total == 0 || has_slot_wall_budget;
        while allow_new_dispatch
            && in_flight.len() < effective_capacity
            && dispatches_total < max_dispatches
        {
            let active_dimensions: HashSet<String> =
                in_flight_dimension_counts.keys().cloned().collect();
            let claimed = claim_next_pool_cell_with_dimensions(
                base_ctx.blackboard.as_ref(),
                &tool_ctx.agent_id,
                annealing,
                &locked_mutating_hosts,
                &in_flight_host_counts,
                &in_flight_carrier_counts,
                &in_flight_surfaces,
                &active_dimensions,
                orthogonal_dual_slot,
                in_flight_phase1 > 0,
            )
            .await?;
            let Some(slot) = claimed else {
                break;
            };
            dispatches_total += 1;
            consecutive_exhausted_synths = 0;
            let slot_seq = dispatches_total;
            let active_sibling_slots: Vec<String> =
                in_flight_slot_labels.values().cloned().collect();
            let host_key = slot.host_key;
            let carrier_key = slot.carrier_key;
            let surface_norm = slot.canonical_surface;
            let canonical_dimension = slot
                .cell
                .canonical_dimension
                .unwrap_or_else(|| AnalysisAspect::from_raw(&slot.cell.dimension).0)
                .as_str()
                .to_owned();
            if slot.is_mutating {
                locked_mutating_hosts.insert(host_key.clone());
            }
            *in_flight_host_counts.entry(host_key.clone()).or_insert(0) += 1;
            *in_flight_carrier_counts
                .entry(carrier_key.clone())
                .or_insert(0) += 1;
            in_flight_surfaces.insert(surface_norm.clone());
            *in_flight_dimension_counts
                .entry(canonical_dimension.clone())
                .or_insert(0) += 1;
            in_flight_slot_labels.insert(
                slot_seq,
                format!("({}, {})", slot.cell.surface_key, slot.cell.dimension),
            );
            if slot.phase == FrontierWavePhase::BreadthFirst {
                in_flight_phase1 += 1;
            }

            if let Some(prog) = driver.progress() {
                prog.emit_stage(
                    &format!("frontier-slot-{dispatches_total}"),
                    &ExecutorKind::Native,
                    Some(if annealing {
                        &driver.config().synthesizer_model
                    } else {
                        &driver.config().worker_model
                    }),
                );
            }

            let pre_total_cells = FrontierMatrix::summary(base_ctx.blackboard.as_ref())
                .await
                .map(|s| s.total)
                .unwrap_or(0);
            let slot_started = Instant::now();
            let pre_ledger_version = current_ledger_version(base_ctx.blackboard.as_ref())
                .await
                .unwrap_or(0);
            let pre_breakthrough_version =
                read_queue_breakthrough_version(base_ctx.blackboard.as_ref()).await;
            let mut origin_consultants: Vec<ConsultantOrigin> = Vec::new();
            let mut seen_attr_ids: HashSet<String> = HashSet::new();
            for orig in slot
                .cell
                .origin_consultant()
                .into_iter()
                .chain(
                    slot.bundled_cells
                        .iter()
                        .filter_map(qioqio_plugins::FrontierCell::origin_consultant),
                )
            {
                if seen_attr_ids.insert(orig.attribution_id.clone()) {
                    origin_consultants.push(orig);
                }
            }
            let pump = driver.pump().clone();
            let bb = Arc::clone(&base_ctx.blackboard);
            let parent_sid = base_ctx.session_id.clone();
            let tctx = tool_ctx.clone();
            let rules = iron_rules.to_vec();
            let max_steps = driver.config().max_steps_per_probe;
            let active_carriers = count_active_carriers(base_ctx.blackboard.as_ref(), slot.phase)
                .await
                .unwrap_or(1);
            let single_carrier_focus = active_carriers <= 1
                && driver.config().single_carrier_auto_focus
                && driver
                    .pump()
                    .pump_config()
                    .focus_escalation
                    .single_carrier_auto_focus;
            let confirmed_cell = slot.cell.effective_trust() == FrontierTrust::Confirmed;
            let auto_focus = confirmed_cell
                && (!slot.bundled_cells.is_empty()
                    || slot.cell.sub_anchors.len() >= 2
                    || (!slot.cell.sub_anchors.is_empty() && pre_total_cells <= 2)
                    || single_carrier_focus);
            let initial_gear = if auto_focus {
                SlotGear::Focus
            } else {
                SlotGear::Probe
            };
            let shared_workspace = resolve_shared_workspace_dir(&tctx.env, None)
                .or_else(|| resolve_shared_workspace_dir(&base_ctx.env, None));
            let wave_opts = FrontierWaveOptions {
                concurrency: Some(capacity),
                max_steps_per_probe: Some(max_steps),
                freeze_inferred: annealing,
                reasoning_effort_override: annealing.then_some(ReasoningEffort::High),
                model_override: annealing.then(|| driver.config().synthesizer_model.clone()),
                initial_gear,
                focus_slot_limiter: (!auto_focus).then(|| Arc::clone(&focus_limiter)),
                bundled_cells: slot.bundled_cells,
                mission_context: mission_context.clone(),
                max_wall_secs_cap: driver.compute_slot_wall_budget_cap(started.elapsed()),
                is_resumed_session: is_resumed_session && dispatches_total <= capacity,
                steering_registry: Some(Arc::clone(&steering_registry)),
                active_sibling_slots,
                shared_workspace,
                lane_tag: Some(format!("slot-{slot_seq}")),
                external_wrapup_epoch: driver.external_wrapup_epoch(),
            };
            let phase = slot.phase;
            let is_mutating = slot.is_mutating;
            let cell = slot.cell;
            in_flight.spawn(async move {
                let outcome = pump
                    .execute_single_cell_probe(
                        cell,
                        phase,
                        &rules,
                        max_steps,
                        &wave_opts,
                        bb,
                        &parent_sid,
                        &tctx,
                    )
                    .await?;
                Ok(CompletedWorkerSlot {
                    slot_seq,
                    phase,
                    host_key,
                    carrier_key,
                    surface_norm,
                    canonical_dimension,
                    is_mutating,
                    annealing,
                    pre_total_cells,
                    slot_started,
                    pre_ledger_version,
                    pre_breakthrough_version,
                    origin_consultants,
                    outcome,
                })
            });
        }

        // If no workers are running: wait for any in-flight background Synthesizer before declaring
        // frontier exhaustion, or invoke final synthesis if evidence exists / goal unmet.
        if in_flight.is_empty() {
            if let Some(handle) = active_synth.take() {
                if let Ok(synth_out) = handle.await {
                    if synth_out.gear == SynthesizerGear::DeepReplan {
                        deep_replan_triggered = true;
                    }
                    if handle_synth_output(
                        driver,
                        goal_prompt,
                        base_ctx,
                        &steering_registry,
                        synth_out,
                        telemetry,
                        total_usage,
                        total_steps,
                        &mut last_synthesized_version,
                        &mut consecutive_incremental_synths,
                        &mut last_synth_summary,
                        &mut goal_reached,
                    )
                    .await?
                    {
                        break;
                    }
                }
                continue;
            }

            if dispatches_total >= max_dispatches {
                break;
            }
            let ev_count = load_active_evidence(base_ctx.blackboard.as_ref())
                .await
                .map(|v| v.len())
                .unwrap_or(0);
            let unmet_goal = driver.config().target_flags > 0 && !goal_reached;
            if should_run_exhausted_final_synthesis(
                unmet_goal,
                ev_count,
                telemetry.synthesizer_invocations,
                consecutive_exhausted_synths,
                total_exhausted_synths,
            ) {
                consecutive_exhausted_synths = consecutive_exhausted_synths.saturating_add(1);
                total_exhausted_synths = total_exhausted_synths.saturating_add(1);
                let budget_horizon = SynthBudgetHorizon {
                    remaining_budget_pct: Some(remaining_pct),
                    remaining_wall_secs: driver.remaining_wall_secs(started.elapsed()),
                    annealing,
                };
                let synth_out = run_synthesizer_snapshot(
                    driver,
                    goal_prompt,
                    base_ctx,
                    "frontier_exhausted_final_synthesis",
                    last_synthesized_version,
                    consecutive_incremental_synths,
                    budget_horizon,
                )
                .await;
                if synth_out.gear == SynthesizerGear::DeepReplan {
                    deep_replan_triggered = true;
                }
                if handle_synth_output(
                    driver,
                    goal_prompt,
                    base_ctx,
                    &steering_registry,
                    synth_out,
                    telemetry,
                    total_usage,
                    total_steps,
                    &mut last_synthesized_version,
                    &mut consecutive_incremental_synths,
                    &mut last_synth_summary,
                    &mut goal_reached,
                )
                .await?
                {
                    break;
                }
                let post_synth = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
                if post_synth.high_priority_remaining > 0 || post_synth.uncovered > 0 {
                    continue;
                }
            }
            break;
        }

        // Wait reactively for EITHER the first worker completion OR background Synthesizer completion.
        enum NextEvent {
            Worker(Option<std::result::Result<Result<CompletedWorkerSlot>, tokio::task::JoinError>>),
            Synth(std::result::Result<BackgroundSynthOutput, tokio::task::JoinError>),
        }

        let next_ev = if let Some(synth_handle) = active_synth.as_mut() {
            tokio::select! {
                w = in_flight.join_next() => NextEvent::Worker(w),
                s = synth_handle => {
                    active_synth = None;
                    NextEvent::Synth(s)
                }
            }
        } else {
            NextEvent::Worker(in_flight.join_next().await)
        };

        match next_ev {
            NextEvent::Synth(Ok(synth_out)) => {
                if synth_out.gear == SynthesizerGear::DeepReplan {
                    deep_replan_triggered = true;
                }
                if handle_synth_output(
                    driver,
                    goal_prompt,
                    base_ctx,
                    &steering_registry,
                    synth_out,
                    telemetry,
                    total_usage,
                    total_steps,
                    &mut last_synthesized_version,
                    &mut consecutive_incremental_synths,
                    &mut last_synth_summary,
                    &mut goal_reached,
                )
                .await?
                {
                    break;
                }
            }
            NextEvent::Synth(Err(_)) => {}
            NextEvent::Worker(None) => {}
            NextEvent::Worker(Some(joined)) => {
                let done = joined.map_err(|err| anyhow::anyhow!("frontier worker join error: {err}"))??;
                if done.is_mutating {
                    locked_mutating_hosts.remove(&done.host_key);
                }
                if let Some(cnt) = in_flight_host_counts.get_mut(&done.host_key) {
                    *cnt = cnt.saturating_sub(1);
                    if *cnt == 0 {
                        in_flight_host_counts.remove(&done.host_key);
                    }
                }
                if let Some(cnt) = in_flight_carrier_counts.get_mut(&done.carrier_key) {
                    *cnt = cnt.saturating_sub(1);
                    if *cnt == 0 {
                        in_flight_carrier_counts.remove(&done.carrier_key);
                    }
                }
                in_flight_surfaces.remove(&done.surface_norm);
                if let Some(cnt) = in_flight_dimension_counts.get_mut(&done.canonical_dimension) {
                    *cnt = cnt.saturating_sub(1);
                    if *cnt == 0 {
                        in_flight_dimension_counts.remove(&done.canonical_dimension);
                    }
                }
                in_flight_slot_labels.remove(&done.slot_seq);
                if done.phase == FrontierWavePhase::BreadthFirst {
                    in_flight_phase1 = in_flight_phase1.saturating_sub(1);
                }

                completions_total += 1;
                telemetry.waves_executed += 1;
                if telemetry.phases_visited.last() != Some(&done.phase) {
                    telemetry.phases_visited.push(done.phase);
                }
                *total_steps = total_steps.saturating_add(done.outcome.used_steps.max(1));
                total_usage.accumulate(&done.outcome.usage);

                let post_summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
                emit_slot_wave_event(base_ctx, completions_total, &done, &post_summary).await;

                if matches!(done.outcome.new_state, FrontierCellState::ScopedTried { .. })
                    && done.outcome.zero_gain_streak >= driver.config().aspect_exhaustion_waves
                {
                    let art_dir = tool_ctx.env.get(ARTIFACTS_DIR_ENV_VAR).map(std::path::PathBuf::from);
                    let ckey = frontier_cell_key(&done.outcome.surface_key, &done.outcome.dimension);
                    if let Ok(Some(exh)) = evaluate_aspect_exhaustion_for_cell(
                        base_ctx.blackboard.as_ref(),
                        &ckey,
                        art_dir.as_deref(),
                        driver.config().aspect_exhaustion_waves,
                        driver.config().aspect_exhaustion_invocations,
                        &base_ctx.agent_id,
                    )
                    .await
                    {
                        let next_dims: Vec<&str> = exh
                            .activated_orthogonal_aspects
                            .iter()
                            .map(|a| a.as_str())
                            .collect();
                        emit_m14_ledger_log(
                            base_ctx.session.as_ref(),
                            &base_ctx.agent_id,
                            "m14_aspect_exhaustion",
                            format!(
                                "paused ({}, {}) after {} zero-gain waves / {} zero-delta invocations; activated orthogonal {:?}",
                                exh.surface_key,
                                exh.exhausted_aspect.as_str(),
                                exh.zero_gain_streak,
                                exh.zero_delta_invocations,
                                next_dims
                            ),
                            Vec::new(),
                        )
                        .await;
                    }
                }

                let slot_gain = done.outcome.verified_facts_added > 0
                    || done.outcome.reopened_cells > 0
                    || done.outcome.invariants_added > 0
                    || post_summary.total > done.pre_total_cells;
                if slot_gain {
                    zero_gain_completions = 0;
                } else {
                    zero_gain_completions = zero_gain_completions.saturating_add(1);
                }

                if !done.origin_consultants.is_empty() {
                    record_council_slot_outcome(base_ctx, &done).await;
                }

                if driver.is_target_goal_satisfied(base_ctx).await? {
                    goal_reached = true;
                    break;
                }

                // Trigger single-flight Synthesizer on demand without blocking foreground slots.
                if active_synth.is_none() {
                    let primitives = count_interesting_primitives(base_ctx.blackboard.as_ref())
                        .await
                        .unwrap_or(0);
                    let primitive_trigger = primitives >= driver.config().synthesizer_primitive_threshold
                        && primitives > last_synthesized_primitives;
                    let plateau_trigger =
                        zero_gain_completions >= driver.config().synthesizer_plateau_waves;
                    let new_evidence_trigger = done.outcome.verified_facts_added > 0
                        && (last_synth_completion == 0
                            || completions_total >= last_synth_completion.saturating_add(2)
                            || done.outcome.reopened_cells > 0);

                    if new_evidence_trigger || primitive_trigger || plateau_trigger {
                        let trigger_reason = if new_evidence_trigger {
                            "new_verified_evidence"
                        } else if primitive_trigger {
                            "interesting_primitives_threshold"
                        } else {
                            "plateau_zero_gain_review"
                        };
                        if primitive_trigger {
                            last_synthesized_primitives = primitives;
                        }
                        if plateau_trigger {
                            zero_gain_completions = 0;
                            deep_replan_triggered = true;
                        }
                        last_synth_completion = completions_total;
                        let rem_pct_now = driver.remaining_budget_pct(
                            *total_steps,
                            total_usage.total(),
                            started.elapsed(),
                        );
                        let budget_horizon = SynthBudgetHorizon {
                            remaining_budget_pct: Some(rem_pct_now),
                            remaining_wall_secs: driver.remaining_wall_secs(started.elapsed()),
                            annealing: rem_pct_now < driver.config().anneal_budget_remaining_pct,
                        };

                        if use_background_synth {
                            active_synth = Some(
                                spawn_background_synthesizer(
                                    driver,
                                    goal_prompt,
                                    base_ctx,
                                    trigger_reason,
                                    last_synthesized_version,
                                    consecutive_incremental_synths,
                                    budget_horizon,
                                )
                                .await?,
                            );
                        } else {
                            let synth_out = run_synthesizer_snapshot(
                                driver,
                                goal_prompt,
                                base_ctx,
                                trigger_reason,
                                last_synthesized_version,
                                consecutive_incremental_synths,
                                budget_horizon,
                            )
                            .await;
                            if synth_out.gear == SynthesizerGear::DeepReplan {
                                deep_replan_triggered = true;
                            }
                            if handle_synth_output(
                                driver,
                                goal_prompt,
                                base_ctx,
                                &steering_registry,
                                synth_out,
                                telemetry,
                                total_usage,
                                total_steps,
                                &mut last_synthesized_version,
                                &mut consecutive_incremental_synths,
                                &mut last_synth_summary,
                                &mut goal_reached,
                            )
                            .await?
                            {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    in_flight.abort_all();
    if let Some(handle) = active_synth.take() {
        handle.abort();
    }

    Ok(PoolExecutionSummary {
        termination,
        goal_reached,
        last_synth_summary,
    })
}

async fn spawn_background_synthesizer(
    driver: &FrontierDriver,
    goal_prompt: &str,
    base_ctx: &ExecutionContext,
    trigger_reason: &str,
    last_synthesized_version: u64,
    consecutive_incremental: u32,
    budget_horizon: SynthBudgetHorizon,
) -> Result<JoinHandle<BackgroundSynthOutput>> {
    let snapshot_version = current_ledger_version(base_ctx.blackboard.as_ref()).await?;
    let summary = FrontierMatrix::summary(base_ctx.blackboard.as_ref()).await?;
    let existing_cells = FrontierMatrix::load_all(base_ctx.blackboard.as_ref()).await?;
    let invariants = load_protocol_invariants(base_ctx.blackboard.as_ref()).await?;
    let evidence = load_active_evidence(base_ctx.blackboard.as_ref()).await?;
    let active_assets = load_active_assets(base_ctx.blackboard.as_ref())
        .await
        .unwrap_or_default();
    let artifacts = load_artifacts(base_ctx.blackboard.as_ref())
        .await
        .unwrap_or_default();
    let active_backlog = existing_cells
        .iter()
        .filter(|c| {
            matches!(
                c.state,
                FrontierCellState::Uncovered
                    | FrontierCellState::ReopenCandidate { .. }
                    | FrontierCellState::EnvError { .. }
            )
        })
        .count();
    let gear = SynthesizerGear::resolve(
        trigger_reason,
        consecutive_incremental,
        active_backlog,
        invariants.len(),
    );
    let effective_slice_cap =
        effective_synth_slice_cap(driver.config().max_slices_per_synthesis, active_backlog);
    let max_cells = match gear {
        SynthesizerGear::Incremental => driver.config().synth_incremental_max_cells,
        SynthesizerGear::DeepReplan => driver.config().synth_max_cells,
    };
    let access_edges = load_access_edges(base_ctx.blackboard.as_ref())
        .await
        .unwrap_or_default();
    let carrier_briefs = if gear == SynthesizerGear::DeepReplan {
        load_all_carrier_briefs(base_ctx.blackboard.as_ref())
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let spill_excerpts = if gear == SynthesizerGear::DeepReplan {
        let mut allowed_roots = vec![
            base_ctx.work_dir.join(".qioqio/spill"),
            base_ctx.work_dir.join(".qioqio/spills"),
            base_ctx.workspace_root.join(".qioqio/spill"),
            base_ctx.workspace_root.join(".qioqio/spills"),
        ];
        if let Some(art_dir) = base_ctx.env.get(ARTIFACTS_DIR_ENV_VAR) {
            allowed_roots.push(std::path::PathBuf::from(art_dir));
        }
        load_bounded_spill_excerpts(
            &evidence,
            &allowed_roots,
            DEFAULT_SYNTH_SPILL_PEEK_FILES,
            DEFAULT_SYNTH_SPILL_PEEK_CHARS,
        )
    } else {
        Vec::new()
    };
    let deferred_alternatives = if gear == SynthesizerGear::DeepReplan {
        load_deferred_alternatives(
            base_ctx.blackboard.as_ref(),
            DEFAULT_DEEP_REPLAN_DEFERRED_ALTS_LIMIT,
        )
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    let anti_false_disproof = driver
        .frontier_ledger()
        .map(|m14| m14.anti_false_disproof_enabled())
        .unwrap_or(true);
    let mut synth_prompt = render_synthesizer_prompt_with_deferred(
        goal_prompt,
        trigger_reason,
        &summary,
        &existing_cells,
        &invariants,
        &evidence,
        &active_assets,
        &artifacts,
        &access_edges,
        &carrier_briefs,
        &spill_excerpts,
        &deferred_alternatives,
        last_synthesized_version,
        SynthesizerPromptLimits {
            max_cells,
            max_evidence: driver.config().synth_max_evidence,
            max_slices: driver.config().max_slices_per_synthesis,
            gear,
            environment_resettable: driver.config().environment_resettable,
            anti_false_disproof,
            remaining_budget_pct: budget_horizon.remaining_budget_pct,
            remaining_wall_secs: budget_horizon.remaining_wall_secs,
            annealing: budget_horizon.annealing,
        },
    );
    if gear == SynthesizerGear::DeepReplan {
        let mut script_roots = vec![
            base_ctx.work_dir.join(".qioqio/worker_scratch"),
            base_ctx.workspace_root.join(".qioqio/worker_scratch"),
        ];
        if let Some(shared_ws) = resolve_shared_workspace_dir(&base_ctx.env, None) {
            if !script_roots.contains(&shared_ws) {
                script_roots.push(shared_ws.clone());
            }
            let shared_scratch = shared_ws.join(".qioqio/worker_scratch");
            if !script_roots.contains(&shared_scratch) {
                script_roots.push(shared_scratch);
            }
        }
        if let Some(art_dir) = base_ctx.env.get(ARTIFACTS_DIR_ENV_VAR) {
            script_roots.push(std::path::PathBuf::from(art_dir).join("scripts"));
            script_roots.push(std::path::PathBuf::from(art_dir).join("invocations"));
        }
        let diversity_block = compute_script_diversity_report(&script_roots).format_block();
        if !diversity_block.is_empty() {
            synth_prompt =
                inject_diversity_telemetry_into_synth_prompt(&synth_prompt, &diversity_block);
        }
    }
    let is_final = trigger_reason == "frontier_exhausted_final_synthesis";
    let tools = driver
        .tool_registry()
        .read()
        .map(|r| r.all_specs())
        .unwrap_or_default();
    let timeout_ms = effective_synth_timeout_ms(if is_final {
        driver.config().synthesizer_final_timeout_secs.saturating_mul(1_000)
    } else {
        driver.config().synthesizer_timeout_secs.saturating_mul(1_000)
    });
    let llm = Arc::clone(driver.synthesizer_llm_for_gear(gear));
    let session = Arc::clone(&base_ctx.session);
    let model = driver.config().synthesizer_model_for_gear(gear).to_owned();
    let gear_prof = match gear {
        SynthesizerGear::Incremental => driver.config().synthesizer_gears.incremental,
        SynthesizerGear::DeepReplan => driver.config().synthesizer_gears.deep,
    };
    let effort_override = gear_prof.effort.or(driver.config().synthesizer_effort);
    let budget_tokens = gear_prof.budget_tokens;
    let guard_limits = gear_prof.guard_limits;
    let static_prefix = driver.effective_synthesizer_prefix().to_owned();
    let reason = trigger_reason.to_owned();
    let liveness = driver.pump().liveness_tracker();
    let council_consultants = if gear == SynthesizerGear::DeepReplan {
        driver.council_consultants().to_vec()
    } else {
        Vec::new()
    };
    let council_timeout_ms = driver
        .config()
        .council_timeout_ms
        .min((timeout_ms / 2).max(15_000));

    Ok(tokio::spawn(async move {
        let synth_agent = AgentId::from_string("frontier-synthesizer");
        let (effective_prompt, council_usage, council_round) = if council_consultants.is_empty() {
            (synth_prompt, TokenUsage::default(), None)
        } else {
            let report = run_deep_replan_council(
                &council_consultants,
                session.as_ref(),
                CouncilCallParams {
                    static_system_prefix: &static_prefix,
                    tools: tools.clone(),
                    base_synth_prompt: &synth_prompt,
                    timeout_ms: council_timeout_ms,
                    liveness: liveness.as_ref(),
                },
            )
            .await;
            let injected = inject_council_opinions_into_synth_prompt(&synth_prompt, &report.opinions);
            let usage = report.total_usage;
            (injected, usage, Some(report))
        };
        let mut result = complete_synthesizer_with_repair(
            llm.as_ref(),
            session.as_ref(),
            &synth_agent,
            SynthCallParams {
                model: &model,
                static_system_prefix: &static_prefix,
                tools,
                synth_prompt: effective_prompt,
                is_final,
                effort_override,
                budget_tokens,
                guard_limits,
                timeout_ms,
                liveness: liveness.as_ref(),
            },
        )
        .await;
        if let Ok((ref mut usage, _, _)) = result {
            usage.accumulate(&council_usage);
        }
        BackgroundSynthOutput {
            trigger_reason: reason,
            gear,
            snapshot_version,
            slice_cap: effective_slice_cap,
            council_round,
            result,
        }
    }))
}

async fn run_synthesizer_snapshot(
    driver: &FrontierDriver,
    goal_prompt: &str,
    base_ctx: &ExecutionContext,
    trigger_reason: &str,
    last_synthesized_version: u64,
    consecutive_incremental: u32,
    budget_horizon: SynthBudgetHorizon,
) -> BackgroundSynthOutput {
    match spawn_background_synthesizer(
        driver,
        goal_prompt,
        base_ctx,
        trigger_reason,
        last_synthesized_version,
        consecutive_incremental,
        budget_horizon,
    )
    .await
    {
        Ok(handle) => match handle.await {
            Ok(out) => out,
            Err(err) => BackgroundSynthOutput {
                trigger_reason: trigger_reason.to_owned(),
                gear: SynthesizerGear::for_trigger(trigger_reason),
                snapshot_version: last_synthesized_version,
                slice_cap: driver.config().max_slices_per_synthesis.max(1),
                council_round: None,
                result: Err(anyhow::anyhow!("synthesizer task join error: {err}")),
            },
        },
        Err(err) => BackgroundSynthOutput {
            trigger_reason: trigger_reason.to_owned(),
            gear: SynthesizerGear::for_trigger(trigger_reason),
            snapshot_version: last_synthesized_version,
            slice_cap: driver.config().max_slices_per_synthesis.max(1),
            council_round: None,
            result: Err(err),
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_synth_output(
    driver: &FrontierDriver,
    goal_prompt: &str,
    base_ctx: &ExecutionContext,
    steering_registry: &FocusSteeringRegistry,
    synth_out: BackgroundSynthOutput,
    telemetry: &mut FrontierDriverTelemetry,
    total_usage: &mut TokenUsage,
    total_steps: &mut usize,
    last_synthesized_version: &mut u64,
    consecutive_incremental_synths: &mut u32,
    last_synth_summary: &mut Option<String>,
    goal_reached: &mut bool,
) -> Result<bool> {
    let synth_agent = AgentId::from_string("frontier-synthesizer");
    // Stage (a): record council round availability/latency/usage even if Lead transiently fails.
    let council_context = if let Some(ref round) = synth_out.council_round {
        if !round.seat_outcomes.is_empty() {
            let mut board = load_council_scoreboard(base_ctx.blackboard.as_ref())
                .await
                .unwrap_or_default();
            let round_seq = board.record_council_round(&round.seat_outcomes);
            let _ = save_council_scoreboard(base_ctx.blackboard.as_ref(), &board, &synth_agent)
                .await;
            Some((round_seq, round.active_seats()))
        } else {
            None
        }
    } else {
        None
    };

    let (usage, mut directive, final_raw) = match synth_out.result {
        Ok(ok) => ok,
        Err(err) => {
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &base_ctx.agent_id,
                "frontier_synthesizer",
                format!("synthesizer transient error (continuing pool): {err}"),
                Vec::new(),
            )
            .await;
            return Ok(false);
        }
    };

    // Stage (b.1): resolve and stamp `ConsultantOrigin` onto Lead-adopted slices, reopens, and
    // promoted (`High`/`Critical`) reprioritizations before applying mutations.
    let mut adopted_by_seat: BTreeMap<String, u64> = BTreeMap::new();
    if let Some((round_seq, ref active_seats)) = council_context {
        stamp_directive_consultant_origins(
            &mut directive,
            round_seq,
            active_seats,
            &mut adopted_by_seat,
        );
    }

    match synth_out.gear {
        SynthesizerGear::DeepReplan => *consecutive_incremental_synths = 0,
        SynthesizerGear::Incremental => {
            *consecutive_incremental_synths = consecutive_incremental_synths.saturating_add(1);
        }
    }
    save_persisted_incremental_synths(
        base_ctx.blackboard.as_ref(),
        *consecutive_incremental_synths,
        &synth_agent,
    )
    .await;

    let slice_cap = synth_out.slice_cap.max(1);
    directive
        .new_slices
        .retain(|s| !is_harness_internal_scratch_uri(&s.uri));
    directive.new_slices.truncate(slice_cap);
    let synth_summary = directive
        .final_summary
        .clone()
        .unwrap_or_else(|| final_raw.trim().to_owned());
    let synth_event_id = base_ctx
        .session
        .append_event(EventEnvelope::new(
            None,
            synth_agent.clone(),
            ExecutorKind::Native,
            EventPayload::VerificationResult {
                verifier: "frontier_synthesizer".to_owned(),
                passed: true,
                summary: format!(
                    "trigger={} gear={} v{} +{} slices +{} inv ~{} merge ~{} reprio -{} sup -{} retire_cells -{} retire_inv | {synth_summary}",
                    synth_out.trigger_reason,
                    synth_out.gear.as_str(),
                    synth_out.snapshot_version,
                    directive.new_slices.len(),
                    directive.new_invariants.len(),
                    directive.merge_cells.len(),
                    directive.reprioritize_cells.len(),
                    directive.supersede_evidence.len(),
                    directive.retire_cells.len(),
                    directive.retire_invariants.len()
                ),
                diagnostics: directive
                    .new_slices
                    .iter()
                    .take(4)
                    .map(|s| format!("slice: {} {:?}", s.uri, s.dims))
                    .collect(),
            },
        ))
        .await?
        .to_string();

    for key in &directive.retire_invariants {
        if let Ok(true) = retire_protocol_invariant(base_ctx.blackboard.as_ref(), key, &synth_agent).await
        {
            let applied_v = current_ledger_version(base_ctx.blackboard.as_ref())
                .await
                .unwrap_or(synth_out.snapshot_version);
            if let Ok(cur_rec) = record_retirement_curation(
                base_ctx.blackboard.as_ref(),
                CurationKind::RetireInvariant,
                synth_out.snapshot_version,
                applied_v,
                key,
                None,
                None,
                "synthesizer_retired_invariant",
                &synth_agent,
            )
            .await
            {
                emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, &cur_rec).await;
            }
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &synth_agent,
                "m14_invariant",
                format!("-invariant [{key}] retired"),
                Vec::new(),
            )
            .await;
        }
    }

    for ov in &directive.alias_overlays {
        if let Ok(rec) = register_surface_alias_overlay(
            base_ctx.blackboard.as_ref(),
            &ov.active_prefix,
            &ov.supersedes_prefix,
            ov.reason.as_deref(),
            Some(&synth_event_id),
            &synth_agent,
        )
        .await
        {
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &synth_agent,
                "m14_alias_overlay",
                format!(
                    "alias_overlay active='{}' supersedes='{}'",
                    rec.active_prefix, rec.supersedes_prefix
                ),
                Vec::new(),
            )
            .await;
        }
    }

    // Async semantic curation (merge duplicate alias cells + supersede contradicted facts),
    // strictly guarded by `snapshot_version` and hard safety redlines (Deliverables immutable).
    if !directive.merge_cells.is_empty()
        && let Ok(merge_rep) = merge_frontier_cells_versioned(
            base_ctx.blackboard.as_ref(),
            &directive.merge_cells,
            synth_out.snapshot_version,
            &synth_agent,
        )
        .await
    {
        telemetry.stale_retirements_skipped = telemetry
            .stale_retirements_skipped
            .saturating_add(merge_rep.skipped_stale);
        for rec in &merge_rep.records {
            emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, rec).await;
        }
        for spec in &directive.merge_cells {
            let dedup = format!("merge:{}:{}", spec.from_surface, spec.into_surface);
            let body = format!(
                "Surface '{}' was merged into canonical '{}'. Wrap up cleanly if your work is superseded ({}).",
                spec.from_surface, spec.into_surface, spec.reason
            );
            let _ = steering_registry
                .steer_matching_surface(
                    &spec.from_surface,
                    SteeringReason::TargetSupersededOrRetired,
                    &dedup,
                    &body,
                )
                .await;
        }
    }

    if !directive.supersede_evidence.is_empty()
        && let Ok(sup_rep) = supersede_evidence_versioned(
            base_ctx.blackboard.as_ref(),
            &directive.supersede_evidence,
            synth_out.snapshot_version,
            &synth_agent,
        )
        .await
    {
        telemetry.stale_retirements_skipped = telemetry
            .stale_retirements_skipped
            .saturating_add(sup_rep.skipped_stale);
        for rec in &sup_rep.records {
            emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, rec).await;
        }
    }

    if !directive.update_artifact_status.is_empty()
        && let Ok(art_rep) = update_artifact_status_versioned(
            base_ctx.blackboard.as_ref(),
            &directive.update_artifact_status,
            synth_out.snapshot_version,
            &synth_agent,
        )
        .await
    {
        for rec in &art_rep.records {
            emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, rec).await;
        }
    }

    if !directive.topology_edges.is_empty()
        && let Ok(topo_rep) = upsert_topology_edges_versioned(
            base_ctx.blackboard.as_ref(),
            &directive.topology_edges,
            synth_out.snapshot_version,
            &synth_agent,
        )
        .await
    {
        telemetry.stale_retirements_skipped = telemetry
            .stale_retirements_skipped
            .saturating_add(topo_rep.skipped_stale);
        for rec in &topo_rep.records {
            emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, rec).await;
        }
        for edge in &directive.topology_edges {
            let host = extract_target_host(&edge.to_entity)
                .unwrap_or_else(|| normalize_host_key(&edge.to_entity));
            let dedup = format!("topo:{}:{}", host, edge.fidelity.as_str());
            let body = format!(
                "Synthesizer recorded topology path to '{}' (fidelity={}, via={}).",
                edge.to_entity,
                edge.fidelity.as_str(),
                edge.from_entity.as_deref().unwrap_or("direct")
            );
            let _ = steering_registry
                .steer_matching_hosts(
                    (!host.is_empty()).then_some(host.as_str()),
                    None,
                    SteeringReason::ChannelUpgrade,
                    &dedup,
                    &body,
                )
                .await;
        }
    }
    let _ = refresh_reachability_bottleneck_boosts(base_ctx.blackboard.as_ref(), &synth_agent).await;

    // Versioned merge guard: ignore retire_cells & reprioritize_cells for any cell mutated AFTER snapshot_version!
    let single_origin = resolve_single_goal_origin(goal_prompt);
    if !directive.reprioritize_cells.is_empty() {
        let mut expanded_specs = Vec::with_capacity(directive.reprioritize_cells.len());
        for spec in &directive.reprioritize_cells {
            expanded_specs.push(spec.clone());
            if let Some(origin) = &single_origin {
                let resolved = resolve_relative_surface_uri(&spec.surface, origin);
                if resolved != spec.surface {
                    let mut alt = spec.clone();
                    alt.surface = resolved;
                    expanded_specs.push(alt);
                }
            }
        }
        if let Ok(reprio_rep) = reprioritize_frontier_cells_versioned(
            base_ctx.blackboard.as_ref(),
            &expanded_specs,
            synth_out.snapshot_version,
            &synth_agent,
        )
        .await
        {
            telemetry.stale_retirements_skipped = telemetry
                .stale_retirements_skipped
                .saturating_add(reprio_rep.skipped_stale);
            for rec in &reprio_rep.records {
                emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, rec).await;
            }
            for spec in &expanded_specs {
                if spec.priority_tier == PriorityTier::Deferred {
                    let dedup = format!("defer:{}", spec.surface);
                    let body = format!(
                        "Surface '{}' was deferred by Synthesizer ({}). Wrap up with concise findings instead of spending extra steps.",
                        spec.surface, spec.reason
                    );
                    let _ = steering_registry
                        .steer_matching_surface(
                            &spec.surface,
                            SteeringReason::TargetSupersededOrRetired,
                            &dedup,
                            &body,
                        )
                        .await;
                }
            }
        }
    }
    let anti_false_disproof = driver
        .frontier_ledger()
        .map(|m14| m14.anti_false_disproof_enabled())
        .unwrap_or(true);
    for rc in &directive.retire_cells {
        let mut targets = vec![rc.surface.clone()];
        if let Some(origin) = &single_origin {
            let resolved = resolve_relative_surface_uri(&rc.surface, origin);
            if resolved != rc.surface {
                targets.push(resolved);
            }
        }
        let effective_proof = if anti_false_disproof
            && synth_out.gear == SynthesizerGear::Incremental
            && rc.closure_proof != ClosureProofKind::StructuralAbsence
        {
            ClosureProofKind::BoundedSample
        } else {
            rc.closure_proof
        };
        for surf_sel in targets {
            if let Ok(rep) = retire_frontier_cells_versioned_with_guard(
                base_ctx.blackboard.as_ref(),
                &surf_sel,
                rc.dimension.as_deref(),
                Some(synth_out.snapshot_version),
                &synth_event_id,
                effective_proof,
                anti_false_disproof,
                &synth_agent,
            )
            .await
            {
                telemetry.stale_retirements_skipped = telemetry
                    .stale_retirements_skipped
                    .saturating_add(rep.skipped_stale_version);
                if rep.soft_demoted > 0 {
                    let note = rc.reason.as_deref().unwrap_or("bounded_retire_soft_demoted");
                    emit_m14_ledger_log(
                        base_ctx.session.as_ref(),
                        &synth_agent,
                        "m14_cell",
                        format!(
                            "soft-demoted {} cells matching {} to deferred (proof={}) | {note}",
                            rep.soft_demoted,
                            surf_sel,
                            effective_proof.as_str()
                        ),
                        Vec::new(),
                    )
                    .await;
                }
                if rep.retired > 0 {
                    let note = rc.reason.as_deref().unwrap_or("synthesizer_retired");
                    let applied_v = current_ledger_version(base_ctx.blackboard.as_ref())
                        .await
                        .unwrap_or(synth_out.snapshot_version);
                    if let Ok(cur_rec) = record_retirement_curation(
                        base_ctx.blackboard.as_ref(),
                        CurationKind::RetireCells,
                        synth_out.snapshot_version,
                        applied_v,
                        &surf_sel,
                        Some(surf_sel.clone()),
                        extract_target_host(&surf_sel),
                        note,
                        &synth_agent,
                    )
                    .await
                    {
                        emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, &cur_rec)
                            .await;
                    }
                    emit_m14_ledger_log(
                        base_ctx.session.as_ref(),
                        &synth_agent,
                        "m14_cell",
                        format!("retired {} cells matching {} | {note}", rep.retired, surf_sel),
                        Vec::new(),
                    )
                    .await;
                    let dedup = format!("retire:{surf_sel}");
                    let body = format!(
                        "Surface '{surf_sel}' was retired by Synthesizer ({note}). Stop probing this branch and emit your concise final verdict JSON."
                    );
                    let _ = steering_registry
                        .steer_matching_surface(
                            &surf_sel,
                            SteeringReason::TargetSupersededOrRetired,
                            &dedup,
                            &body,
                        )
                        .await;
                }
            }
        }
    }

    if anti_false_disproof
        && synth_out.gear == SynthesizerGear::DeepReplan
        && !directive.reopen_cells.is_empty()
    {
        let mut bounded_reopens = directive
            .reopen_cells
            .iter()
            .take(MAX_SYNTH_REOPENS_PER_TICK)
            .cloned()
            .collect::<Vec<_>>();
        if let Some(origin) = &single_origin {
            for spec in &mut bounded_reopens {
                spec.surface = resolve_relative_surface_uri(&spec.surface, origin);
            }
        }
        if let Ok(rep) = reopen_frontier_cells_versioned(
            base_ctx.blackboard.as_ref(),
            &bounded_reopens,
            synth_out.snapshot_version,
            &synth_agent,
        )
        .await
        {
            for rec in &rep.records {
                emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, rec).await;
            }
        }
    }

    if !directive.new_slices.is_empty() {
        normalize_synth_new_slices_for_ledger(
            base_ctx.blackboard.as_ref(),
            &mut directive.new_slices,
            goal_prompt,
        )
        .await;
        let dim_refs: Vec<&str> = driver
            .config()
            .default_sink_dimensions
            .iter()
            .map(String::as_str)
            .collect();
        let _ = ingest_frontier_records(
            base_ctx.blackboard.as_ref(),
            &directive.new_slices,
            &dim_refs,
            Some(synth_event_id.as_str()),
            &synth_agent,
        )
        .await;
        // Grant a temporary, self-revoking `DeepReplanPivot` boost (+0.25) to newly emitted
        // `DeepReplan` (including Multi-Model Council) uncovered high/critical slices so Slot #1
        // immediately executes fresh orthogonal proposals ahead of stale pre-replan reopen cells.
        if synth_out.gear == SynthesizerGear::DeepReplan {
            boost_deep_replan_new_slices(
                base_ctx.blackboard.as_ref(),
                &directive.new_slices,
                &synth_agent,
            )
            .await;
        }
    }

    // Stage (b.2): persist Lead adjudication verdicts & effective adopted counts on scoreboard.
    if let Some((round_seq, ref active_seats)) = council_context {
        let mut board = load_council_scoreboard(base_ctx.blackboard.as_ref())
            .await
            .unwrap_or_default();
        board.record_lead_adjudication(
            round_seq,
            active_seats,
            &adopted_by_seat,
            &directive.council_adjudications,
        );
        let _ = save_council_scoreboard(base_ctx.blackboard.as_ref(), &board, &synth_agent).await;
    }

    for inv in &directive.new_invariants {
        if let Ok(saved) = register_protocol_invariant_scoped(
            base_ctx.blackboard.as_ref(),
            &inv.key,
            &inv.rule,
            inv.effective_scope(),
            inv.priority,
            Some(synth_event_id.as_str()),
            driver.config().max_protocol_invariants,
            &synth_agent,
        )
        .await
        {
            emit_m14_ledger_log(
                base_ctx.session.as_ref(),
                &synth_agent,
                "m14_invariant",
                format!("+invariant [{}]: {}", saved.key, saved.rule),
                Vec::new(),
            )
            .await;
            let host_opt = match &saved.scope {
                qioqio_plugins::m14_frontier_ledger::InvariantScope::ServiceHost(h) => Some(h.as_str()),
                qioqio_plugins::m14_frontier_ledger::InvariantScope::Global => None,
            };
            let dedup = format!("inv:{}", saved.key);
            let body = format!("New constraint [{}]: {}", saved.key, saved.rule);
            let _ = steering_registry
                .steer_matching_hosts(
                    host_opt,
                    None,
                    SteeringReason::CrossSliceEvidence,
                    &dedup,
                    &body,
                )
                .await;
        }
    }

    if !directive.brief_updates.is_empty() {
        for spec in directive
            .brief_updates
            .iter()
            .take(MAX_SYNTH_BRIEF_UPDATES_PER_TICK)
        {
            let mut delta = spec.delta.clone();
            if anti_false_disproof {
                delta.stamp_disproved_boundaries(
                    BoundaryAuthor::SynthesizerAudited,
                    None,
                    None,
                    Some(&synth_event_id),
                );
            }
            if let Ok(Some(saved)) = merge_carrier_brief_delta(
                base_ctx.blackboard.as_ref(),
                &spec.carrier_key,
                &delta,
                &synth_agent,
            )
            .await
            {
                emit_m14_ledger_log(
                    base_ctx.session.as_ref(),
                    &synth_agent,
                    "m14_carrier_brief",
                    format!(
                        "updated brief [{}] v{} (premises={}, disproved={}, next={})",
                        saved.carrier_key,
                        saved.ledger_version,
                        saved.verified_premises.len(),
                        saved.disproved_boundaries.len(),
                        saved.next_entry_hypothesis.len()
                    ),
                    Vec::new(),
                )
                .await;
            }
        }
    }

    if !directive.deferred_alternatives.is_empty() {
        let bounded_deferred: Vec<_> = directive
            .deferred_alternatives
            .iter()
            .take(MAX_DEFERRED_ALTS_PER_TICK)
            .cloned()
            .collect();
        if let Ok(defer_rep) = record_deferred_alternatives_versioned(
            base_ctx.blackboard.as_ref(),
            &bounded_deferred,
            synth_out.snapshot_version,
            &synth_agent,
        )
        .await
        {
            for rec in &defer_rep.records {
                emit_m14_curation_event(base_ctx.session.as_ref(), &synth_agent, rec).await;
            }
        }
    }

    if driver.config().environment_resettable && directive.reset_environment {
        let reset_reason = directive
            .reset_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("synthesizer recommended environment reset");
        emit_m14_ledger_log(
            base_ctx.session.as_ref(),
            &synth_agent,
            "environment_lifecycle",
            format!(
                "reset_recommended: {}",
                reset_reason.trim().to_owned()
            ),
            Vec::new(),
        )
        .await;
    }

    *last_synthesized_version = (*last_synthesized_version).max(synth_out.snapshot_version);
    telemetry.synthesizer_invocations += 1;
    *total_steps = total_steps.saturating_add(1);
    total_usage.accumulate(&usage);
    if let Some(s) = directive.final_summary {
        *last_synth_summary = Some(s);
    }
    if directive.goal_complete {
        let target_flags = driver.config().target_flags;
        let target_satisfied = if target_flags > 0 {
            driver.is_target_goal_satisfied(base_ctx).await?
        } else {
            false
        };
        let high_prio_rem = if target_flags == 0 {
            FrontierMatrix::summary(base_ctx.blackboard.as_ref())
                .await?
                .high_priority_remaining
        } else {
            0
        };
        if should_accept_goal_complete(target_flags, target_satisfied, high_prio_rem) {
            *goal_reached = true;
            return Ok(true);
        }
    }
    Ok(false)
}

async fn emit_slot_wave_event(
    base_ctx: &ExecutionContext,
    slot_idx: usize,
    done: &CompletedWorkerSlot,
    post_summary: &qioqio_plugins::m14_frontier_ledger::FrontierSummary,
) {
    let covered_delta = usize::from(
        !done.outcome.rejected_duplicate_scope && done.outcome.new_state.is_covered(),
    );
    let diag = json!({
        "wave": slot_idx,
        "phase": done.phase.as_str(),
        "dispatched": 1,
        "serialized_mutating": done.is_mutating,
        "host_key": done.host_key,
        "covered_delta": covered_delta,
        "verified_facts_delta": done.outcome.verified_facts_added,
        "extensions_granted": done.outcome.extensions_granted,
        "final_gear": done.outcome.final_gear.as_str(),
        "high_priority_remaining": post_summary.high_priority_remaining,
        "annealing": done.annealing,
    })
    .to_string();
    let summary = format!(
        "Slot #{slot_idx} ({}, {}) [gear={}] complete: +{covered_delta} covered, +{} facts, {} high-priority remaining",
        done.outcome.surface_key,
        done.outcome.dimension,
        done.outcome.final_gear.as_str(),
        done.outcome.verified_facts_added,
        post_summary.high_priority_remaining
    );
    emit_m14_ledger_log(
        base_ctx.session.as_ref(),
        &base_ctx.agent_id,
        "frontier_driver_wave",
        summary,
        vec![diag],
    )
    .await;
}

/// Normalizes Synthesizer `new_slices` relative routes (`[VERB ]/path`) using pure RFC-3986 syntax
/// against the ledger's sole known remote origin (falling back to `goal_prompt`) before upserting
/// into `FrontierMatrix`, and stamps `origin_host` on hostless local surfaces.
pub(crate) async fn normalize_synth_new_slices_for_ledger(
    store: &dyn qioqio_core::BlackboardStore,
    records: &mut [FrontierSinkRecord],
    goal_prompt: &str,
) {
    if records.is_empty() {
        return;
    }
    let existing_cells = FrontierMatrix::load_all(store).await.unwrap_or_default();
    let existing_artifacts = load_all_artifacts(store).await.unwrap_or_default();
    if let Some(sole_origin) =
        resolve_sole_ledger_remote_origin(&existing_cells, &existing_artifacts, goal_prompt)
    {
        for rec in records.iter_mut() {
            rec.uri = normalize_single_remote_relative_route(&rec.uri, &sole_origin);
        }
        let norm_host = extract_target_host(&sole_origin).or_else(|| {
            let h = normalize_host_key(&sole_origin);
            (!h.is_empty()).then_some(h)
        });
        stamp_local_surface_origin_host(records, norm_host.as_deref());
    }
}

const SYNTH_CADENCE_BB_KEY: &str = "frontier/meta/synth_cadence";
const DEEP_REPLAN_PIVOT_BOOST_TTL: u64 = 128;

async fn boost_deep_replan_new_slices(
    store: &dyn qioqio_core::BlackboardStore,
    slices: &[FrontierSinkRecord],
    author: &AgentId,
) {
    let target_uris: Vec<String> = slices
        .iter()
        .filter(|s| {
            matches!(
                s.priority_tier,
                None | Some(PriorityTier::Critical) | Some(PriorityTier::High)
            )
        })
        .map(|s| s.uri.clone())
        .collect();
    if target_uris.is_empty() {
        return;
    }
    let _ = qioqio_plugins::m14_frontier_ledger::boost_deep_replan_surfaces(
        store,
        &target_uris,
        DEEP_REPLAN_PIVOT_BOOST_TTL,
        author,
    )
    .await;
}

async fn load_persisted_incremental_synths(store: &dyn qioqio_core::BlackboardStore) -> u32 {
    store
        .read(SYNTH_CADENCE_BB_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|entry| {
            entry
                .value
                .get("consecutive_incremental")
                .and_then(serde_json::Value::as_u64)
        })
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0)
}

async fn save_persisted_incremental_synths(
    store: &dyn qioqio_core::BlackboardStore,
    consecutive_incremental: u32,
    author: &AgentId,
) {
    let _ = store
        .write(qioqio_core::BlackboardEntry::new(
            SYNTH_CADENCE_BB_KEY,
            qioqio_core::BlackboardLayer::Working,
            qioqio_core::BlackboardEntryKind::Fact,
            json!({ "consecutive_incremental": consecutive_incremental }),
            author.clone(),
        ))
        .await;
}

async fn read_queue_breakthrough_version(store: &dyn qioqio_core::BlackboardStore) -> u64 {
    store
        .read(QUEUE_SNAPSHOT_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|entry| serde_json::from_value::<QueuePrioritySnapshot>(entry.value).ok())
        .map(|snap| snap.breakthrough_version)
        .unwrap_or(0)
}

fn stamp_directive_consultant_origins(
    directive: &mut SynthesizerDirective,
    round_seq: u64,
    active_seats: &[qioqio_plugins::m14_frontier_ledger::CouncilSeatMeta],
    adopted_by_seat: &mut BTreeMap<String, u64>,
) {
    for slice in &mut directive.new_slices {
        if let Some(raw) = slice.origin_consultant.as_deref()
            && let Some(seat) = resolve_consultant_ref(raw, active_seats)
        {
            let origin = ConsultantOrigin::from_seat(seat, round_seq, &slice.uri);
            if let Ok(val) = serde_json::to_value(&origin) {
                let map = slice
                    .meta
                    .get_or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                if let Some(obj) = map.as_object_mut() {
                    obj.insert(ORIGIN_CONSULTANT_META_KEY.to_owned(), val);
                }
            }
            *adopted_by_seat.entry(seat.seat_key.clone()).or_insert(0) += 1;
        }
    }
    for spec in &mut directive.reopen_cells {
        if let Some(raw) = spec.origin_consultant.as_deref()
            && let Some(seat) = resolve_consultant_ref(raw, active_seats)
        {
            let target = format!("{}:{}", spec.surface, spec.required_new_scope);
            spec.resolved_origin = Some(ConsultantOrigin::from_seat(seat, round_seq, &target));
            *adopted_by_seat.entry(seat.seat_key.clone()).or_insert(0) += 1;
        }
    }
    for spec in &mut directive.reprioritize_cells {
        if matches!(spec.priority_tier, PriorityTier::High | PriorityTier::Critical)
            && let Some(raw) = spec.origin_consultant.as_deref()
            && let Some(seat) = resolve_consultant_ref(raw, active_seats)
        {
            spec.resolved_origin =
                Some(ConsultantOrigin::from_seat(seat, round_seq, &spec.surface));
            *adopted_by_seat.entry(seat.seat_key.clone()).or_insert(0) += 1;
        }
    }
}

async fn record_council_slot_outcome(base_ctx: &ExecutionContext, done: &CompletedWorkerSlot) {
    let bb = base_ctx.blackboard.as_ref();
    let elapsed_secs = done.slot_started.elapsed().as_secs_f64();
    let env_error = matches!(done.outcome.new_state, FrontierCellState::EnvError { .. })
        || done.outcome.downgraded_to_env_error;

    let slot_breakthrough = if env_error {
        false
    } else {
        let verified_state = matches!(done.outcome.new_state, FrontierCellState::Verified { .. });
        let fresh_bt_ev = has_slot_breakthrough_evidence(
            bb,
            done.pre_ledger_version,
            &done.outcome.evidence_event_id,
            &done.outcome.surface_key,
        )
        .await
        .unwrap_or(false);
        let post_bt_v = if done.outcome.verified_facts_added > 0 {
            read_queue_breakthrough_version(bb).await
        } else {
            done.pre_breakthrough_version
        };
        verified_state || fresh_bt_ev || post_bt_v > done.pre_breakthrough_version
    };

    let has_gain = !env_error
        && (done.outcome.verified_facts_added > 0
            || done.outcome.invariants_added > 0
            || done.outcome.reopened_cells > 0
            || slot_breakthrough);

    let attr = WorkerOutcomeAttribution {
        surface: done.outcome.surface_key.clone(),
        facts_added: done.outcome.verified_facts_added,
        has_gain,
        breakthrough: slot_breakthrough,
        elapsed_secs,
        env_error,
    };

    let mut board = load_council_scoreboard(bb).await.unwrap_or_default();
    let mut changed = false;
    for origin in &done.origin_consultants {
        if board.record_worker_outcome(origin, &attr) {
            changed = true;
        }
    }
    if changed {
        let synth_agent = AgentId::from_string("frontier-synthesizer");
        let _ = save_council_scoreboard(bb, &board, &synth_agent).await;
    }
}

#[cfg(test)]
mod council_attribution_tests {
    use super::*;
    use qioqio_core::InMemoryBlackboardStore;
    use qioqio_plugins::m14_frontier_ledger::{
        CouncilAdjudicationOp, CouncilRoundSeatOutcome, CouncilSeatMeta, CouncilVerdict,
        ScoreStatus,
    };

    #[tokio::test]
    async fn stamp_and_score_end_to_end_across_slice_and_worker_outcomes() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("frontier-synthesizer");
        let seats = vec![
            CouncilSeatMeta::new("council-1", "glm-5.4", "premise_loop_auditor"),
            CouncilSeatMeta::new("council-2", "deepseek-flash", "clean_room_constructor"),
        ];

        let mut board = load_council_scoreboard(&store).await.unwrap();
        let r1 = board.record_council_round(&[
            CouncilRoundSeatOutcome {
                seat: seats[0].clone(),
                ok: true,
                latency_ms: 8000,
                output_chars: 1400,
                input_tokens: 2000,
                output_tokens: 500,
                cached_tokens: 0,
                error_kind: None,
            },
            CouncilRoundSeatOutcome {
                seat: seats[1].clone(),
                ok: true,
                latency_ms: 4000,
                output_chars: 2200,
                input_tokens: 2000,
                output_tokens: 700,
                cached_tokens: 1500,
                error_kind: None,
            },
        ]);

        let mut dir = SynthesizerDirective {
            new_slices: vec![FrontierSinkRecord {
                uri: "local://work/target_blob".to_owned(),
                dims: vec!["computation_and_transform".to_owned()],
                trust: FrontierTrust::Inferred,
                priority_tier: Some(PriorityTier::Critical),
                origin_consultant: Some("council-2".to_owned()),
                ..Default::default()
            }],
            council_adjudications: vec![CouncilAdjudicationOp {
                seat: "council-1".to_owned(),
                verdict: CouncilVerdict::RejectedContradictsEvidence,
                reason: Some("contradicts ev-1".to_owned()),
            }],
            ..SynthesizerDirective::default()
        };

        let mut adopted = BTreeMap::new();
        stamp_directive_consultant_origins(&mut dir, r1, &seats, &mut adopted);
        assert_eq!(adopted.get(&seats[1].seat_key).copied(), Some(1));
        assert!(dir.new_slices[0].meta.as_ref().unwrap().get(ORIGIN_CONSULTANT_META_KEY).is_some());

        ingest_frontier_records(
            &store,
            &dir.new_slices,
            &["computation_and_transform"],
            Some("ev-synth-1"),
            &author,
        )
        .await
        .unwrap();
        let cell = FrontierMatrix::get_cell(&store, "work/target_blob", "computation_and_transform")
            .await
            .unwrap()
            .expect("ingested slice cell");
        let origin = cell
            .origin_consultant()
            .expect("ingested cell must preserve origin_consultant");
        assert_eq!(origin.seat_key, seats[1].seat_key);

        board.record_lead_adjudication(r1, &seats, &adopted, &dir.council_adjudications);
        board.record_worker_outcome(
            &origin,
            &WorkerOutcomeAttribution {
                surface: cell.surface_key.clone(),
                facts_added: 2,
                has_gain: true,
                breakthrough: true,
                elapsed_secs: 24.0,
                env_error: false,
            },
        );
        save_council_scoreboard(&store, &board, &author)
            .await
            .unwrap();

        let reloaded = load_council_scoreboard(&store).await.unwrap();
        let s_ds = &reloaded.seats[&seats[1].seat_key];
        let s_glm = &reloaded.seats[&seats[0].seat_key];
        assert_eq!(s_ds.status, ScoreStatus::Scored);
        assert_eq!(s_ds.net_score, Some(85.0));
        assert_eq!(s_glm.status, ScoreStatus::Scored);
        assert_eq!(s_glm.net_score, Some(-15.0));
    }

    #[tokio::test]
    async fn single_carrier_orthogonal_dual_slot_only_unlocks_on_resumed_or_post_plateau_distinct_aspects() {
        // Cold Phase 1 single-carrier stays at 1 even with >= 2 distinct aspects.
        assert_eq!(effective_pool_concurrency_for_state(3, 1, true, false, 3), 1);
        // Resumed / post-plateau with only 1 distinct aspect stays at 1.
        assert_eq!(effective_pool_concurrency_for_state(3, 1, true, true, 1), 1);
        // Resumed / post-plateau with base_capacity == 1 stays at 1.
        assert_eq!(effective_pool_concurrency_for_state(1, 1, true, true, 3), 1);
        // Resumed / post-plateau with base_capacity >= 2 and >= 2 distinct aspects unlocks min(base, 2).
        assert_eq!(effective_pool_concurrency_for_state(3, 1, true, true, 2), 2);
        assert_eq!(effective_pool_concurrency_for_state(2, 1, true, true, 4), 2);
        // Multi-carrier still restores full base_capacity.
        assert_eq!(effective_pool_concurrency_for_state(3, 2, true, true, 2), 3);

        // Claiming with orthogonal_dual_slot enforces strictly distinct canonical AnalysisAspects.
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("pool-test");
        FrontierMatrix::upsert_cell(
            &store,
            "file://./target.bin",
            "computation_and_transform",
            1.0,
            false,
            &author,
        )
        .await
        .unwrap();
        FrontierMatrix::upsert_cell(
            &store,
            "file://./target.bin",
            "runtime_and_trace",
            1.0,
            false,
            &author,
        )
        .await
        .unwrap();
        FrontierMatrix::upsert_cell(
            &store,
            "file://./target.bin",
            "vm_opcodes", // maps to computation_and_transform
            1.0,
            false,
            &author,
        )
        .await
        .unwrap();

        let empty_set = HashSet::new();
        let empty_counts = HashMap::new();
        let ready_aspects =
            count_ready_distinct_non_mutating_aspects(&store, false, false, &empty_set)
                .await
                .unwrap();
        assert_eq!(ready_aspects, 2);

        let slot1 = claim_next_pool_cell_with_dimensions(
            &store,
            &author,
            false,
            &empty_set,
            &empty_counts,
            &empty_counts,
            &empty_set,
            &empty_set,
            true,
            false,
        )
        .await
        .unwrap()
        .expect("slot 1 claimed");
        assert!(slot1.bundled_cells.is_empty(), "dual-slot mode must not bundle sibling aspects into slot 1");

        let dim1 = slot1
            .cell
            .canonical_dimension
            .unwrap_or_else(|| AnalysisAspect::from_raw(&slot1.cell.dimension).0)
            .as_str()
            .to_owned();
        let in_flight_dims = HashSet::from([dim1.clone()]);
        let in_flight_surfs = HashSet::from([slot1.canonical_surface.clone()]);

        let slot2 = claim_next_pool_cell_with_dimensions(
            &store,
            &author,
            false,
            &empty_set,
            &empty_counts,
            &empty_counts,
            &in_flight_surfs,
            &in_flight_dims,
            true,
            false,
        )
        .await
        .unwrap()
        .expect("slot 2 claimed on orthogonal aspect");
        let dim2 = slot2
            .cell
            .canonical_dimension
            .unwrap_or_else(|| AnalysisAspect::from_raw(&slot2.cell.dimension).0)
            .as_str()
            .to_owned();
        assert_ne!(dim1, dim2, "slot 2 must target a strictly distinct canonical AnalysisAspect");

        // A 3rd claim while both canonical aspects are in flight must return None.
        let both_dims = HashSet::from([dim1, dim2]);
        let slot3 = claim_next_pool_cell_with_dimensions(
            &store,
            &author,
            false,
            &empty_set,
            &empty_counts,
            &empty_counts,
            &in_flight_surfs,
            &both_dims,
            true,
            false,
        )
        .await
        .unwrap();
        assert!(slot3.is_none(), "no duplicate canonical aspect may be dispatched concurrently");
    }

    #[tokio::test]
    async fn deferred_alternatives_roundtrip_from_directive_to_m14_and_deep_replan_snapshot() {
        let store = InMemoryBlackboardStore::new();
        let author = AgentId::from_string("frontier-synthesizer");

        let raw = r#"{"op":"defer_alt","label":"worker_branch_b","reason":"redundant with canonical parser path","batch_tag":"round-2","evidence_id":"ev-22"}
{"op":"defer_alt","surface_or_hypothesis":"http://198.51.100.5:8080/old_api","reason":"endpoint retired with 410","ev":"ev-23"}
{"op":"summary","goal_complete":false,"text":"deferred low-yield branches"}"#;
        let dir = super::super::driver_frontier_helpers::parse_synthesizer_directive_checked(raw)
            .expect("valid directive");
        assert_eq!(dir.deferred_alternatives.len(), 2);

        let rep = record_deferred_alternatives_versioned(
            &store,
            &dir.deferred_alternatives,
            4,
            &author,
        )
        .await
        .expect("persist deferred alternatives");
        assert_eq!(rep.applied, 2);

        let loaded = load_deferred_alternatives(&store, DEFAULT_DEEP_REPLAN_DEFERRED_ALTS_LIMIT)
            .await
            .expect("load deferred alternatives");
        assert_eq!(loaded.len(), 2);

        let prompt = render_synthesizer_prompt_with_deferred(
            "verify backend endpoints",
            "plateau_zero_gain_review",
            &qioqio_plugins::m14_frontier_ledger::FrontierSummary::default(),
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &loaded,
            0,
            SynthesizerPromptLimits {
                gear: SynthesizerGear::DeepReplan,
                ..SynthesizerPromptLimits::default()
            },
        );
        assert!(prompt.contains("deferred_alternatives (do NOT re-propose"));
        assert!(prompt.contains("worker_branch_b"));
        assert!(prompt.contains("batch=round-2"));
        assert!(prompt.contains("ev=ev-22"));
        assert!(prompt.contains("http://198.51.100.5:8080/old_api"));
    }

    #[test]
    fn counted_target_goal_complete_requires_target_satisfaction_not_empty_high_priority() {
        // Multi-deliverable target (e.g. 6 flags) with 0 high-priority remaining but only 4/6
        // deliverables satisfied MUST NOT accept premature goal_complete early exit.
        assert!(!should_accept_goal_complete(6, false, 0));
        assert!(!should_accept_goal_complete(1, false, 0));
        assert!(should_accept_goal_complete(6, true, 3));
        assert!(should_accept_goal_complete(1, true, 0));

        // Open-ended target (`target_flags == 0`) retains high-priority exhaustion semantics.
        assert!(should_accept_goal_complete(0, false, 0));
        assert!(!should_accept_goal_complete(0, false, 2));
    }

    #[test]
    fn exhausted_final_synthesis_runs_for_unmet_counted_goals_after_incremental_synths() {
        // Even after 5 normal incremental synths in a multi-deliverable round, emptying the
        // frontier while the goal is still unmet MUST trigger rescue DeepReplan synthesis.
        assert!(should_run_exhausted_final_synthesis(true, 12, 5, 0, 0));
        assert!(should_run_exhausted_final_synthesis(true, 12, 6, 1, 1));
        // Consecutive empty-frontier retries stop at 2 to prevent looping when no cells are added.
        assert!(!should_run_exhausted_final_synthesis(true, 12, 7, 2, 2));
        // After a worker dispatches (resetting consecutive to 0), additional rescue passes work up to cap 4.
        assert!(should_run_exhausted_final_synthesis(true, 12, 9, 0, 2));
        assert!(should_run_exhausted_final_synthesis(true, 12, 10, 0, 3));
        assert!(!should_run_exhausted_final_synthesis(true, 12, 11, 0, 4));

        // Open-ended goals keep exact single-synthesis-when-unsynthesized behavior.
        assert!(should_run_exhausted_final_synthesis(false, 3, 0, 0, 0));
        assert!(!should_run_exhausted_final_synthesis(false, 3, 1, 0, 0));
        assert!(!should_run_exhausted_final_synthesis(false, 0, 0, 0, 0));
    }
}
