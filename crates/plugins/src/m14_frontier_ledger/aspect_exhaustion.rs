//! Domain-agnostic `(Carrier, AnalysisAspect)` zero-gain exhaustion gate (`M14`).
//!
//! Prevents single-carrier or stagnant frontier cells from burning repeated waves inside one
//! non-productive [`AnalysisAspect`] (e.g. repeatedly executing distinct zero-delta scripts under
//! `computation_and_transform`) while uncovered orthogonal aspects (such as `structure_and_surface`
//! or `runtime_and_trace`) remain unexplored.

use std::collections::BTreeSet;
use std::path::Path;

use chrono::Utc;
use qioqio_core::{AgentId, BlackboardStore, CoreResult};
use serde::{Deserialize, Serialize};

use super::dimensions::{AnalysisAspect, WaitCondition, bump_ledger_version, extract_target_host};
use super::matrix::{
    DEFAULT_PRIORITY, FrontierCell, FrontierCellState, FrontierMatrix, FrontierTrust,
};
use super::policy::{
    BoostReason, PriorityBoostLease, PriorityTier, normalize_surface_identity, upsert_boost_lease,
};
use super::provenance::{
    DEFAULT_MAX_INVOCATIONS_PER_SURFACE, load_prior_invocations_for_carrier,
};

/// Default consecutive zero-gain waves on one `(surface, aspect)` before evaluating exhaustion.
pub const DEFAULT_ASPECT_EXHAUSTION_WAVES: u32 = 2;
/// Default cumulative zero-delta prior invocations on the carrier before pausing the aspect.
pub const DEFAULT_ASPECT_EXHAUSTION_INVOCATIONS: usize = 8;
/// Short-lived revocable bonus granted to orthogonal sibling aspects on the same carrier.
pub const ORTHOGONAL_ASPECT_BOOST_BONUS: f64 = 0.12;
/// Version TTL for orthogonal aspect pivot boost leases.
pub const ORTHOGONAL_ASPECT_BOOST_TTL: u64 = 15;
/// Legacy constant retained for backward compatibility (`1.0 + ORTHOGONAL_ASPECT_BOOST_BONUS`).
pub const ORTHOGONAL_ASPECT_BOOST_PRIORITY: f64 = 1.12;

/// Diagnostic summary returned when a `(surface, aspect)` transitions to
/// [`WaitCondition::AwaitingOrthogonalAspect`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AspectExhaustionReport {
    pub exhausted_cell_key: String,
    pub surface_key: String,
    pub exhausted_aspect: AnalysisAspect,
    pub zero_gain_streak: u32,
    pub zero_delta_invocations: usize,
    pub activated_orthogonal_aspects: Vec<AnalysisAspect>,
}

fn preferred_orthogonal_aspects(exhausted: AnalysisAspect) -> Vec<AnalysisAspect> {
    match exhausted {
        AnalysisAspect::ComputationAndTransform => vec![
            AnalysisAspect::StructureAndSurface,
            AnalysisAspect::RuntimeAndTrace,
            AnalysisAspect::DataflowAndInput,
        ],
        AnalysisAspect::StructureAndSurface => vec![
            AnalysisAspect::DataflowAndInput,
            AnalysisAspect::RuntimeAndTrace,
            AnalysisAspect::StateAndIdentity,
        ],
        AnalysisAspect::DataflowAndInput => vec![
            AnalysisAspect::StateAndIdentity,
            AnalysisAspect::StructureAndSurface,
            AnalysisAspect::RuntimeAndTrace,
        ],
        AnalysisAspect::StateAndIdentity => vec![
            AnalysisAspect::DataflowAndInput,
            AnalysisAspect::DependencyAndPivot,
            AnalysisAspect::StructureAndSurface,
        ],
        AnalysisAspect::RuntimeAndTrace => vec![
            AnalysisAspect::StructureAndSurface,
            AnalysisAspect::ComputationAndTransform,
            AnalysisAspect::DataflowAndInput,
        ],
        AnalysisAspect::DependencyAndPivot => vec![
            AnalysisAspect::StructureAndSurface,
            AnalysisAspect::StateAndIdentity,
            AnalysisAspect::DataflowAndInput,
        ],
    }
}

/// Evaluates whether a completed `ScopedTried` cell has exhausted its zero-gain budget on its
/// current [`AnalysisAspect`]. When `zero_gain_streak >= min_waves` and cumulative zero-delta
/// invocations on its carrier reach `min_zero_delta_invocations`, pauses further auto-expansion
/// on this aspect (`WaitCondition::AwaitingOrthogonalAspect`, `expandable = false`) and boosts
/// or seeds orthogonal aspects on the same carrier.
pub async fn evaluate_aspect_exhaustion_for_cell(
    store: &dyn BlackboardStore,
    cell_key: &str,
    artifacts_dir: Option<&Path>,
    min_waves: u32,
    min_zero_delta_invocations: usize,
    author: &AgentId,
) -> CoreResult<Option<AspectExhaustionReport>> {
    if min_waves == 0 || min_zero_delta_invocations == 0 {
        return Ok(None);
    }
    let all_cells = FrontierMatrix::load_all(store).await?;
    let Some(mut target_cell) = all_cells.iter().find(|c| c.cell_key == cell_key).cloned() else {
        return Ok(None);
    };
    if target_cell.is_sealed_deliverable()
        || target_cell.circuit_broken
        || target_cell.wait_condition.is_waiting()
        || target_cell.zero_gain_streak < min_waves
    {
        return Ok(None);
    }
    if !matches!(target_cell.state, FrontierCellState::ScopedTried { .. }) {
        return Ok(None);
    }

    let invocations = load_prior_invocations_for_carrier(
        store,
        &target_cell,
        artifacts_dir,
        DEFAULT_MAX_INVOCATIONS_PER_SURFACE.max(min_zero_delta_invocations),
    )
    .await
    .unwrap_or_default();
    let zero_delta_invocations = invocations
        .iter()
        .filter(|inv| !inv.yielded_ledger_delta)
        .count();
    if zero_delta_invocations < min_zero_delta_invocations {
        return Ok(None);
    }

    let exhausted_aspect = target_cell
        .canonical_dimension
        .unwrap_or_else(|| AnalysisAspect::from_raw(&target_cell.dimension).0);
    let now = Utc::now();

    if let FrontierCellState::ScopedTried {
        ref mut expandable, ..
    } = target_cell.state
    {
        *expandable = false;
    }
    target_cell.wait_condition = WaitCondition::AwaitingOrthogonalAspect {
        exhausted_aspect: exhausted_aspect.as_str().to_owned(),
        zero_delta_invocations,
    };
    target_cell.ledger_version = bump_ledger_version(store, author).await?;
    target_cell.updated_at = now;
    FrontierMatrix::write_cell(store, &target_cell, author).await?;

    // Boost any existing uncovered sibling aspects on the same normalized surface, or seed
    // orthogonal aspects when the carrier had no remaining uncovered siblings.
    let target_norm = normalize_surface_identity(&target_cell.surface_key);
    let mut existing_aspects = BTreeSet::new();
    let mut activated = Vec::new();
    for mut sibling in all_cells {
        if normalize_surface_identity(&sibling.surface_key) != target_norm {
            continue;
        }
        let sib_aspect = sibling
            .canonical_dimension
            .unwrap_or_else(|| AnalysisAspect::from_raw(&sibling.dimension).0);
        existing_aspects.insert(sib_aspect);
        if sib_aspect == exhausted_aspect
            || sibling.is_sealed_deliverable()
            || sibling.circuit_broken
            || sibling.wait_condition.is_waiting()
            || sibling.priority_tier == Some(PriorityTier::Deferred)
            || !sibling.state.is_dispatchable()
        {
            continue;
        }
        let ver = bump_ledger_version(store, author).await?;
        upsert_boost_lease(
            &mut sibling.active_boosts,
            PriorityBoostLease {
                reason: BoostReason::OrthogonalAspectPivot,
                granted_for_key: Some(target_cell.cell_key.clone()),
                target_host: extract_target_host(&target_cell.surface_key),
                bonus: ORTHOGONAL_ASPECT_BOOST_BONUS,
                granted_at_version: ver,
                ttl_versions: ORTHOGONAL_ASPECT_BOOST_TTL,
            },
        );
        sibling.ledger_version = ver;
        sibling.updated_at = now;
        FrontierMatrix::write_cell(store, &sibling, author).await?;
        if !activated.contains(&sib_aspect) {
            activated.push(sib_aspect);
        }
    }

    if activated.is_empty() {
        for candidate in preferred_orthogonal_aspects(exhausted_aspect) {
            if existing_aspects.contains(&candidate) {
                continue;
            }
            let (mut seeded, _) = FrontierMatrix::upsert_cell_with_tier(
                store,
                &target_cell.surface_key,
                candidate.as_str(),
                DEFAULT_PRIORITY,
                Some(PriorityTier::Normal),
                FrontierTrust::Confirmed,
                None,
                None,
                author,
            )
            .await?;
            let ver = bump_ledger_version(store, author).await?;
            upsert_boost_lease(
                &mut seeded.active_boosts,
                PriorityBoostLease {
                    reason: BoostReason::OrthogonalAspectPivot,
                    granted_for_key: Some(target_cell.cell_key.clone()),
                    target_host: extract_target_host(&target_cell.surface_key),
                    bonus: ORTHOGONAL_ASPECT_BOOST_BONUS,
                    granted_at_version: ver,
                    ttl_versions: ORTHOGONAL_ASPECT_BOOST_TTL,
                },
            );
            seeded.ledger_version = ver;
            seeded.updated_at = now;
            FrontierMatrix::write_cell(store, &seeded, author).await?;
            activated.push(candidate);
            if activated.len() >= 2 {
                break;
            }
        }
    }

    Ok(Some(AspectExhaustionReport {
        exhausted_cell_key: target_cell.cell_key,
        surface_key: target_cell.surface_key,
        exhausted_aspect,
        zero_gain_streak: target_cell.zero_gain_streak,
        zero_delta_invocations,
        activated_orthogonal_aspects: activated,
    }))
}

/// Formats a compact domain-agnostic diagnostic banner when an aspect is paused due to
/// zero-gain exhaustion so downstream orthogonal slices have objective provenance.
pub fn format_aspect_exhaustion_note(cell: &FrontierCell) -> Option<String> {
    if let WaitCondition::AwaitingOrthogonalAspect {
        exhausted_aspect,
        zero_delta_invocations,
    } = &cell.wait_condition
    {
        return Some(format!(
            "paused aspect={exhausted_aspect} after {zero_delta_invocations} zero-delta invocations"
        ));
    }
    None
}
