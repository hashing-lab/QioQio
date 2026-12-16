//! Budget-reserved, non-truncatable `<frontier_probe_slice>` projection, ephemeral worker
//! `$PWD` isolation RAII guard, and progress-driven auto-extension state for `M11::FrontierPump`.
//!
//! Guarantees:
//! 1. Focus header and trailing `action_contract` + JSON output schema are rendered FIRST and
//!    their exact byte length is reserved before filling reference sections — neither is EVER
//!    truncated.
//! 2. ALL active `Deliverable`s, live health-checked `AssetLeaseRecord`s, shared read-only
//!    `ArtifactRecord`s, scoped `ProtocolInvariant`s, and `iron_rules` are prioritized ahead of
//!    lower-tier evidence (and protected from eviction by large mission prompts).
//! 3. `ProtocolInvariant`s are filtered to `Global` + matching `ServiceHost` and ranked by
//!    `(exact host match > priority > newest updated_at)` with zero alphabetical `truncate(10)`.
//! 4. `EvidenceRecord`s are recalled in strict 5-tier relevance order preserving up to
//!    `evidence_clip_chars` (default `480`) chars plus `spill_path` pointers, with optional
//!    `max_expanded_evidence_items` pointer compaction and `max_mission_digest_chars` spilling.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use chrono::Utc;
use qioqio_core::BlackboardStore;

use crate::m14_frontier_ledger::alias_overlay::{
    SurfaceAliasOverlay, superseded_prefixes_for_surface, surface_matches_overlay_prefix,
};
use crate::m14_frontier_ledger::artifacts::{ArtifactKind, ArtifactRecord, ArtifactStatus};
use crate::m14_frontier_ledger::brief::{CarrierBrief, format_carrier_brief_lines};
use crate::m14_frontier_ledger::carrier::{ArtifactAliasIndex, same_carrier_surface};
use crate::m14_frontier_ledger::curation::{
    DEFAULT_SLICE_CURATION_LIMIT, LedgerCurationRecord, format_curation_summary,
};
use crate::m14_frontier_ledger::dimensions::{extract_target_host, hosts_match};
use crate::m14_frontier_ledger::governance::AssetLeaseRecord;
use crate::m14_frontier_ledger::lease_host::DetachedLeaseManager;
use super::steering::FocusSteeringRegistry;
use crate::m14_frontier_ledger::reachability::AccessPath;
use crate::m14_frontier_ledger::ledger::{
    EvidenceKind, EvidenceRecord, InvariantScope, ProtocolInvariant, ReopenScope,
};
use crate::m14_frontier_ledger::matrix::FrontierCell;
use crate::m14_frontier_ledger::policy::{FrontierWavePhase, normalize_surface_identity};
use crate::m14_frontier_ledger::provenance::PriorInvocationRecord;
use crate::state_bridge::consts::DEFAULT_WORKER_SCRATCH_DIR_REL;

use super::slice_layout::{
    REFERENCE_SECTION_HEADER, assemble_slice, extract_mission_anchors_block,
    format_evidence_entry, format_evidence_lines, format_prior_invocation_line,
    prepare_mission_section, prepare_mission_section_with_override, push_section_within_budget,
    render_action_contract_footer, render_focus_header, section_byte_cost,
};
use super::types::SliceLayoutConfig;

pub const DEFAULT_MAX_PROBE_SLICE_BYTES: usize = 65_536;
pub const DEFAULT_MISSION_CONTEXT_MAX_CHARS: usize = 32_768;
pub const DEFAULT_EVIDENCE_CLIP_CHARS: usize = 480;
pub const DEFAULT_SLICE_MAX_INVARIANTS: usize = 32;
pub const DEFAULT_SLICE_MAX_ASSETS: usize = 16;
pub const DEFAULT_SLICE_MAX_ARTIFACTS: usize = 16;
pub const DEFAULT_SLICE_MAX_PRIOR_INVOCATIONS: usize = 8;
pub const DEFAULT_SLICE_MAX_EVIDENCE: usize = 48;
pub const DEFAULT_PROBE_EXTENSION_STEPS: usize = 8;
pub const DEFAULT_PROBE_EXTENSION_TIMEOUT_SECS: u64 = 180;
pub const DEFAULT_PROBE_MAX_EXTENSIONS: u8 = 2;
/// Environment variable pointing cold workers to a persistent cross-round shared workspace
/// directory while each concurrent worker still executes in its own ephemeral `lane-<tag>/` cwd.
pub const SHARED_WORKSPACE_ENV_VAR: &str = "QIOQIO_SHARED_WORKSPACE";

/// Resolves an optional persistent cross-round shared workspace directory from an explicit
/// override, worker `ToolContext.env`, or process `QIOQIO_SHARED_WORKSPACE` env var.
pub fn resolve_shared_workspace_dir(
    env: &std::collections::BTreeMap<String, String>,
    explicit: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(path) = explicit
        && !path.as_os_str().is_empty()
    {
        return Some(path.to_path_buf());
    }
    if let Some(raw) = env
        .get(SHARED_WORKSPACE_ENV_VAR)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(raw));
    }
    std::env::var(SHARED_WORKSPACE_ENV_VAR)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Typed configuration governing cold-worker context slice projection budgets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SliceProjectionConfig {
    pub max_slice_bytes: usize,
    pub max_mission_context_chars: usize,
    pub evidence_clip_chars: usize,
    pub max_invariants: usize,
    pub max_assets: usize,
    pub max_artifacts: usize,
    pub max_prior_invocations: usize,
    pub max_evidence_items: usize,
    /// When `Some(n)`, expands only the top `n` highest-priority evidence items and emits compact
    /// single-line pointers (`id | kind | surface | spill_path`) for remaining items.
    pub max_expanded_evidence_items: Option<usize>,
    /// When `Some(n)` and `mission_context` exceeds `n` chars, spills the full mission prompt to
    /// disk and projects a concise digest + `full_path` pointer.
    pub max_mission_digest_chars: Option<usize>,
    /// Enables explicit inverted-pyramid layout (`focus:` -> `reference` -> `action_contract:`).
    pub inverted_pyramid_layout: bool,
}

impl Default for SliceProjectionConfig {
    fn default() -> Self {
        let layout = SliceLayoutConfig::default();
        Self {
            max_slice_bytes: DEFAULT_MAX_PROBE_SLICE_BYTES,
            max_mission_context_chars: DEFAULT_MISSION_CONTEXT_MAX_CHARS,
            evidence_clip_chars: DEFAULT_EVIDENCE_CLIP_CHARS,
            max_invariants: DEFAULT_SLICE_MAX_INVARIANTS,
            max_assets: DEFAULT_SLICE_MAX_ASSETS,
            max_artifacts: DEFAULT_SLICE_MAX_ARTIFACTS,
            max_prior_invocations: DEFAULT_SLICE_MAX_PRIOR_INVOCATIONS,
            max_evidence_items: DEFAULT_SLICE_MAX_EVIDENCE,
            max_expanded_evidence_items: layout.max_expanded_evidence_items,
            max_mission_digest_chars: layout.max_mission_digest_chars,
            inverted_pyramid_layout: layout.inverted_pyramid_layout,
        }
    }
}

impl SliceProjectionConfig {
    /// Applies a [`SliceLayoutConfig`] bundle onto this projection configuration.
    pub fn with_layout(mut self, layout: SliceLayoutConfig) -> Self {
        self.max_expanded_evidence_items = layout.max_expanded_evidence_items;
        self.max_mission_digest_chars = layout.max_mission_digest_chars;
        self.inverted_pyramid_layout = layout.inverted_pyramid_layout;
        self
    }
}

/// Complete typed inputs required to project a cold worker's `<frontier_probe_slice>`.
pub struct SliceProjectionInput<'a> {
    pub cell: &'a FrontierCell,
    pub phase: FrontierWavePhase,
    pub mission_context: Option<&'a str>,
    pub invariants: &'a [ProtocolInvariant],
    pub active_assets: &'a [AssetLeaseRecord],
    pub artifacts: &'a [ArtifactRecord],
    pub prior_invocations: &'a [PriorInvocationRecord],
    pub evidence: &'a [EvidenceRecord],
    pub curations: &'a [LedgerCurationRecord],
    pub fallback_core_facts: &'a [String],
    pub iron_rules: &'a [String],
    pub max_steps: usize,
    pub work_dir: Option<&'a Path>,
    pub artifacts_dir: Option<&'a Path>,
    pub active_sibling_slots: Vec<String>,
    pub config: SliceProjectionConfig,
}

fn select_scoped_invariants<'a>(
    invariants: &'a [ProtocolInvariant],
    cell_host: Option<&str>,
    limit: usize,
) -> Vec<&'a ProtocolInvariant> {
    let mut scored: Vec<(u8, &'a ProtocolInvariant)> = Vec::new();
    for inv in invariants {
        match &inv.scope {
            InvariantScope::Global => scored.push((0, inv)),
            InvariantScope::ServiceHost(host) => {
                if let Some(ch) = cell_host
                    && hosts_match(host, ch)
                {
                    scored.push((1, inv));
                }
            }
        }
    }
    scored.sort_by(|(match_a, a), (match_b, b)| {
        match_b
            .cmp(match_a)
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.key.cmp(&b.key))
    });
    scored.into_iter().take(limit).map(|(_, inv)| inv).collect()
}

fn rank_evidence_for_cell<'a>(
    cell: &FrontierCell,
    cell_host: Option<&str>,
    superseded_prefixes: &[String],
    artifacts: &[ArtifactRecord],
    evidence: &'a [EvidenceRecord],
    limit: usize,
) -> Vec<&'a EvidenceRecord> {
    let aliases = ArtifactAliasIndex::from_records(artifacts);
    let cell_surf_norm = normalize_surface_identity(&cell.surface_key);
    let mut tier1_linked = Vec::new();
    let mut tier2_same_surface = Vec::new();
    let mut tier3_host_primitives = Vec::new();
    let mut tier4_cross_host_pivots = Vec::new();
    let mut tier5_global_facts = Vec::new();

    for rec in evidence {
        if rec.kind == EvidenceKind::Deliverable {
            continue; // Already pinned in dedicated deliverables section.
        }
        let rec_host = rec
            .target_host
            .as_deref()
            .or(rec.target_surface.as_deref())
            .and_then(|s| extract_target_host(s).or_else(|| Some(s.to_owned())));
        let alias_inherited = !superseded_prefixes.is_empty()
            && (rec.target_surface.as_deref().is_some_and(|t| {
                superseded_prefixes
                    .iter()
                    .any(|p| surface_matches_overlay_prefix(t, p))
            }) || rec_host.as_deref().is_some_and(|rh| {
                superseded_prefixes
                    .iter()
                    .any(|p| surface_matches_overlay_prefix(rh, p))
            }));
        let same_host = alias_inherited
            || match (cell_host, rec_host.as_deref()) {
                (Some(ch), Some(rh)) => hosts_match(ch, rh),
                _ => false,
            };
        let same_surface = rec.target_surface.as_deref().is_some_and(|t| {
            normalize_surface_identity(t) == cell_surf_norm
                || same_carrier_surface(t, &cell.surface_key, &aliases)
        });

        if cell.linked_evidence_ids.contains(&rec.id)
            || cell.linked_evidence_ids.contains(&rec.key)
        {
            tier1_linked.push(rec);
        } else if same_surface {
            tier2_same_surface.push(rec);
        } else if rec.kind == EvidenceKind::InterestingPrimitive && same_host {
            tier3_host_primitives.push(rec);
        } else if rec.reopen_scope == ReopenScope::CrossSurface
            || rec.kind == EvidenceKind::InterestingPrimitive
        {
            tier4_cross_host_pivots.push(rec);
        } else {
            tier5_global_facts.push(rec);
        }
    }

    let sort_newest = |v: &mut Vec<&'a EvidenceRecord>| {
        v.sort_by(|a, b| {
            b.recorded_at
                .cmp(&a.recorded_at)
                .then_with(|| a.key.cmp(&b.key))
        });
    };
    sort_newest(&mut tier1_linked);
    sort_newest(&mut tier2_same_surface);
    sort_newest(&mut tier3_host_primitives);
    sort_newest(&mut tier4_cross_host_pivots);
    sort_newest(&mut tier5_global_facts);

    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(limit.min(evidence.len()));
    for tier in [
        tier1_linked,
        tier2_same_surface,
        tier3_host_primitives,
        tier4_cross_host_pivots,
        tier5_global_facts,
    ] {
        for rec in tier {
            if out.len() >= limit {
                return out;
            }
            if seen.insert(rec.id.as_str()) {
                out.push(rec);
            }
        }
    }
    out
}

/// Renders a strictly budget-reserved `<frontier_probe_slice>` prompt whose focus header and
/// trailing `action_contract` + JSON output schema are NEVER truncated.
pub fn render_probe_slice_structured(input: SliceProjectionInput<'_>) -> String {
    render_probe_slice_structured_bundled(input, &[])
}

/// Variant of [`render_probe_slice_structured`] that merges sibling ready `bundled_cells` on the
/// same local cohesive carrier into a unified Focus slice header (`bundled_aspects`, merged
/// `intent_tags`, `sub_anchors`, `linked_evidence_ids`, and `tried_scopes`).
pub fn render_probe_slice_structured_bundled(
    input: SliceProjectionInput<'_>,
    bundled_cells: &[FrontierCell],
) -> String {
    render_probe_slice_structured_with_overlays(input, bundled_cells, &[])
}

/// Overlay-aware variant of [`render_probe_slice_structured_bundled`] that recalls durable
/// evidence from any superseded prefixes aliased onto `input.cell` via append-only
/// [`SurfaceAliasOverlay`] entries without mutating historical records.
pub fn render_probe_slice_structured_with_overlays(
    input: SliceProjectionInput<'_>,
    bundled_cells: &[FrontierCell],
    overlays: &[SurfaceAliasOverlay],
) -> String {
    render_probe_slice_structured_with_context(input, bundled_cells, overlays, None)
}

/// Full context-aware variant that also injects a deterministically resolved active [`AccessPath`]
/// (1–2 compact lines + merged live `reuse_handles`) into the non-truncatable `focus:` header.
pub fn render_probe_slice_structured_with_context(
    input: SliceProjectionInput<'_>,
    bundled_cells: &[FrontierCell],
    overlays: &[SurfaceAliasOverlay],
    access_path: Option<&AccessPath>,
) -> String {
    render_probe_slice_structured_with_brief(input, bundled_cells, overlays, access_path, None)
}

/// Full context-aware variant that additionally projects an optional bounded [`CarrierBrief`]
/// into the reference section (after `active_assets`, never bloating the `focus:` header).
pub fn render_probe_slice_structured_with_brief(
    input: SliceProjectionInput<'_>,
    bundled_cells: &[FrontierCell],
    overlays: &[SurfaceAliasOverlay],
    access_path: Option<&AccessPath>,
    carrier_brief: Option<&CarrierBrief>,
) -> String {
    render_probe_slice_structured_with_workspace(
        input,
        bundled_cells,
        overlays,
        access_path,
        carrier_brief,
        None,
    )
}

/// Full context-aware variant that additionally surfaces a persistent cross-round
/// `shared_workspace` (`$QIOQIO_SHARED_WORKSPACE`) in the non-truncatable `focus:` header while
/// keeping `input.work_dir` as the worker's isolated per-lane scratch directory.
pub fn render_probe_slice_structured_with_workspace(
    input: SliceProjectionInput<'_>,
    bundled_cells: &[FrontierCell],
    overlays: &[SurfaceAliasOverlay],
    access_path: Option<&AccessPath>,
    carrier_brief: Option<&CarrierBrief>,
    shared_workspace: Option<&Path>,
) -> String {
    let merged_owned: Option<FrontierCell> = if bundled_cells.is_empty() {
        None
    } else {
        let mut merged = input.cell.clone();
        let mut seen_scopes: BTreeSet<String> = merged
            .tried_scopes
            .iter()
            .map(|r| r.scope_key.clone())
            .collect();
        for sib in bundled_cells {
            merged.intent_tags.extend(sib.intent_tags.iter().cloned());
            merged.sub_anchors.extend(sib.sub_anchors.iter().cloned());
            merged
                .linked_evidence_ids
                .extend(sib.linked_evidence_ids.iter().cloned());
            for rec in &sib.tried_scopes {
                if seen_scopes.insert(rec.scope_key.clone()) {
                    merged.tried_scopes.push(rec.clone());
                }
            }
        }
        Some(merged)
    };
    let cell = merged_owned.as_ref().unwrap_or(input.cell);
    let cell_host = extract_target_host(&cell.surface_key);
    let inverted = input.config.inverted_pyramid_layout;

    let lifted_mission = input
        .mission_context
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| extract_mission_anchors_block(raw).map(|(anchor, rest)| (anchor, rest, raw)));
    let mut base_header = render_focus_header(&input, cell, bundled_cells, access_path);
    if let Some(shared_dir) = shared_workspace {
        let indent = if inverted { "  " } else { "" };
        base_header.push_str(&format!(
            "\n{indent}shared_workspace: {} (persistent cross-round ${SHARED_WORKSPACE_ENV_VAR}; store reusable scripts and extracted files here; keep ephemeral temp files in work_dir)",
            shared_dir.display()
        ));
    }
    let header = match &lifted_mission {
        Some((anchor, _, _)) => format!(
            "{base_header}\n<mission_anchors immutable=\"true\">\n{anchor}\n</mission_anchors>"
        ),
        None => base_header,
    };
    let footer = render_action_contract_footer(input.phase, !bundled_cells.is_empty(), inverted);
    let ref_banner_cost = if inverted {
        REFERENCE_SECTION_HEADER.len().saturating_add(1)
    } else {
        0
    };
    let reserved = header
        .len()
        .saturating_add(footer.len())
        .saturating_add(2)
        .saturating_add(ref_banner_cost);
    let mut remaining_bytes = input.config.max_slice_bytes.saturating_sub(reserved);
    let mut middle_sections: Vec<String> = Vec::new();
    let clip_len = if input.config.evidence_clip_chars == 0 {
        0
    } else {
        input.config.evidence_clip_chars.max(120)
    };

    // Prepare exempt-pinned reference sections up front so a large mission prompt can never evict
    // pinned deliverables, scoped protocol invariants, or iron rules under tight slice budgets.
    const DELIVERABLES_HDR: &str = "pinned_deliverables (SEALED — already achieved; do NOT re-collect or re-submit these values; reuse captured facts/leases ONLY for remaining targets):";
    const INVARIANTS_HDR: &str = "protocol_invariants (verified target constraints):";
    const IRON_RULES_HDR: &str = "iron_rules:";
    const ACTIVE_ASSETS_HDR: &str =
        "active_assets (live verified reusable handles — reuse before creating weaker channels):";

    let now = Utc::now();
    let mut sorted_assets: Vec<&AssetLeaseRecord> = input.active_assets.iter().collect();
    sorted_assets.sort_by(|a, b| {
        let ma = a
            .target
            .as_deref()
            .is_some_and(|t| cell_host.as_deref().is_some_and(|ch| hosts_match(t, ch)));
        let mb = b
            .target
            .as_deref()
            .is_some_and(|t| cell_host.as_deref().is_some_and(|ch| hosts_match(t, ch)));
        mb.cmp(&ma).then_with(|| a.id.cmp(&b.id))
    });
    let asset_lines: Vec<String> = sorted_assets
        .into_iter()
        .take(input.config.max_assets)
        .map(|asset| {
            let listen = asset
                .local_listen_addr
                .as_deref()
                .map(|a| format!(" listen={a}"))
                .unwrap_or_default();
            let tgt = asset
                .target
                .as_deref()
                .map(|t| format!(" target={t}"))
                .unwrap_or_default();
            let verify = asset
                .verify_cmd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|c| format!(" verify=`{c}`"))
                .unwrap_or_default();
            let notes = asset
                .notes
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|n| format!(" note=\"{n}\""))
                .unwrap_or_default();
            let expiry_suffix = asset
                .expiration_status_label_at(now)
                .map(|lbl| format!(" {lbl}"))
                .unwrap_or_default();
            format!(
                "  - [{}] {} ({}{tgt}{listen}){verify}{notes}{expiry_suffix}",
                asset.kind, asset.id, asset.handle
            )
        })
        .collect();

    let deliverable_lines: Vec<String> = input
        .evidence
        .iter()
        .filter(|e| e.kind == EvidenceKind::Deliverable)
        .map(|e| format_evidence_entry(e, clip_len))
        .collect();
    let selected_invs =
        select_scoped_invariants(input.invariants, cell_host.as_deref(), input.config.max_invariants);
    let inv_lines: Vec<String> = selected_invs
        .iter()
        .map(|inv| {
            let scope_tag = match &inv.scope {
                InvariantScope::Global => String::new(),
                InvariantScope::ServiceHost(h) => format!(" [host:{h}]"),
            };
            format!("  - {}{scope_tag}: {}", inv.key, inv.rule)
        })
        .collect();
    let rule_lines: Vec<String> = input.iron_rules.iter().map(|r| format!("  - {r}")).collect();

    let pinned_reserved = section_byte_cost(DELIVERABLES_HDR, &deliverable_lines)
        .saturating_add(section_byte_cost(ACTIVE_ASSETS_HDR, &asset_lines))
        .saturating_add(section_byte_cost(INVARIANTS_HDR, &inv_lines))
        .saturating_add(section_byte_cost(IRON_RULES_HDR, &rule_lines));

    // 0. Mission context or spilled mission_digest + full_path pointer.
    let mission_section = match &lifted_mission {
        Some((_, rest, raw_full)) => {
            prepare_mission_section_with_override(rest, raw_full, &input)
        }
        None => prepare_mission_section(&input),
    };
    if let Some((mission_hdr, mission_lines)) = mission_section {
        let avail_for_mission = remaining_bytes.saturating_sub(pinned_reserved);
        let mut mission_budget = avail_for_mission;
        push_section_within_budget(
            &mut middle_sections,
            &mut mission_budget,
            &mission_hdr,
            &mission_lines,
        );
        let mission_used = avail_for_mission.saturating_sub(mission_budget);
        remaining_bytes = remaining_bytes.saturating_sub(mission_used);
    }

    // 1. Pin ALL active Deliverables so workers never repeat achieved objectives.
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        DELIVERABLES_HDR,
        &deliverable_lines,
    );

    // 2. Scoped & prioritized ProtocolInvariants (Global + matching ServiceHost).
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        INVARIANTS_HDR,
        &inv_lines,
    );

    // 2b. Pin iron rules right after protocol_invariants so large artifact/evidence lists
    //     cannot evict scope and safety boundaries under tight slice budgets.
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        IRON_RULES_HDR,
        &rule_lines,
    );

    // 2c. Honest attribution of recent Synthesizer ledger curations relevant to this target.
    let curation_lines: Vec<String> = input
        .curations
        .iter()
        .take(DEFAULT_SLICE_CURATION_LIMIT)
        .map(|c| format!("  - {}", format_curation_summary(c)))
        .collect();
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "ledger_curations (synthesizer — revisable by live tool evidence):",
        &curation_lines,
    );

    // 3. Live health-checked AssetLeases (preferring same-host / hostless first, pinned against eviction).
    if asset_lines.is_empty() {
        let none_line = "active_assets: none".to_owned();
        if remaining_bytes > none_line.len() + 1 {
            remaining_bytes -= none_line.len() + 1;
            middle_sections.push(none_line);
        }
    } else {
        push_section_within_budget(
            &mut middle_sections,
            &mut remaining_bytes,
            ACTIVE_ASSETS_HDR,
            &asset_lines,
        );
    }

    // 3b. Bounded per-carrier structured working-memory brief (when available).
    if let Some(brief) = carrier_brief {
        let brief_lines = format_carrier_brief_lines(brief);
        push_section_within_budget(
            &mut middle_sections,
            &mut remaining_bytes,
            "carrier_brief (bounded cross-wave working memory — verify against live tool output):",
            &brief_lines,
        );
    }

    // 4. Shared read-only Artifact index applicable to target host / global.
    // Filter out Superseded and Broken artifacts by default and highlight the newest Active
    // VerifiedScript first so cold-start workers reuse it directly.
    let mut active_matching_artifacts: Vec<&ArtifactRecord> = input
        .artifacts
        .iter()
        .filter(|art| art.status == ArtifactStatus::Active)
        .filter(|art| match (&art.target_host, cell_host.as_deref()) {
            (Some(ah), Some(ch)) => hosts_match(ah, ch),
            (None, _) => true,
            (Some(_), None) => true,
        })
        .collect();
    let newest_verified_script_id: Option<String> = active_matching_artifacts
        .iter()
        .filter(|art| art.kind == ArtifactKind::VerifiedScript)
        .max_by(|a, b| {
            a.recorded_at
                .cmp(&b.recorded_at)
                .then_with(|| b.artifact_id.cmp(&a.artifact_id))
        })
        .map(|art| art.artifact_id.clone());
    if let Some(ref latest_id) = newest_verified_script_id {
        active_matching_artifacts.sort_by_key(|art| usize::from(&art.artifact_id != latest_id));
    }
    let artifact_lines: Vec<String> = active_matching_artifacts
        .into_iter()
        .take(input.config.max_artifacts)
        .map(|art| {
            let host_note = art
                .target_host
                .as_deref()
                .map(|h| format!(" host={h}"))
                .unwrap_or_default();
            let latest_tag = if newest_verified_script_id.as_deref() == Some(art.artifact_id.as_str())
            {
                " [LATEST ACTIVE VERIFIED SCRIPT — verify assumptions against live state before reusing]"
            } else {
                ""
            };
            format!(
                "  - [{}] {} -> $QIOQIO_ARTIFACTS_DIR/{}{host_note} (ev:{}, {}B){latest_tag}",
                art.kind.as_str(),
                art.artifact_id,
                art.rel_path,
                art.evidence_event_id,
                art.byte_len
            )
        })
        .collect();
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "shared_artifacts (read-only):",
        &artifact_lines,
    );

    // 4b. Prior executed invocations on this surface (compact conclusion + payload path).
    let invocation_lines: Vec<String> = input
        .prior_invocations
        .iter()
        .take(input.config.max_prior_invocations)
        .map(|inv| format_prior_invocation_line(inv, inverted))
        .collect();
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "prior_invocations (executed on this surface — inspect/diff instead of repeating verbatim):",
        &invocation_lines,
    );

    // 5. Relevance-ranked Evidence recall (5 strict tiers) with optional expansion cap + pointers.
    let superseded_prefixes = superseded_prefixes_for_surface(&cell.surface_key, overlays);
    let ranked_ev = rank_evidence_for_cell(
        cell,
        cell_host.as_deref(),
        &superseded_prefixes,
        input.artifacts,
        input.evidence,
        input.config.max_evidence_items,
    );
    let ev_lines = format_evidence_lines(
        &ranked_ev,
        input.fallback_core_facts,
        clip_len,
        input.config.max_evidence_items,
        input.config.max_expanded_evidence_items,
    );
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "verified_evidence:",
        &ev_lines,
    );

    assemble_slice(&header, &middle_sections, &footer, inverted)
}

/// Thread-safe objective progress counter updated in real time by per-step sink ingestion
/// inside a cold probe, driving automatic budget extensions on verified gains.
#[derive(Debug, Default)]
pub struct ProbeProgressTracker {
    gains: AtomicUsize,
    surfaces_discovered: AtomicUsize,
    breakthroughs: AtomicUsize,
    delta_call_ids: StdMutex<HashSet<String>>,
}

impl ProbeProgressTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_gains(&self, gains: usize, new_surfaces: usize) {
        if gains > 0 {
            self.gains.fetch_add(gains, Ordering::SeqCst);
        }
        if new_surfaces > 0 {
            self.surfaces_discovered
                .fetch_add(new_surfaces, Ordering::SeqCst);
        }
    }

    pub fn record_breakthrough(&self, count: usize) {
        if count > 0 {
            self.breakthroughs.fetch_add(count, Ordering::SeqCst);
        }
    }

    pub fn total_breakthroughs(&self) -> usize {
        self.breakthroughs.load(Ordering::SeqCst)
    }

    pub fn record_gain_call_id(&self, call_id: &str) {
        if !call_id.trim().is_empty() {
            self.delta_call_ids
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(call_id.to_owned());
        }
    }

    pub fn snapshot_delta_call_ids(&self) -> HashSet<String> {
        self.delta_call_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn total_gains(&self) -> usize {
        self.gains.load(Ordering::SeqCst)
    }

    pub fn surfaces_discovered(&self) -> usize {
        self.surfaces_discovered.load(Ordering::SeqCst)
    }
}

/// Per-step real-time sink ingestion handle attached to [`super::frontier_pump_slice::ProbeRuntimeGuardPlugin`].
#[derive(Clone)]
pub struct ProbeLiveSinkHook {
    pub blackboard: Arc<dyn BlackboardStore>,
    pub sink_cursors: Arc<StdMutex<HashMap<PathBuf, u64>>>,
    pub default_sink_dims: Vec<String>,
    pub artifacts_dir: Option<PathBuf>,
    pub lease_manager: Option<Arc<DetachedLeaseManager>>,
    pub converge_dimensions: bool,
    pub wave_phase: FrontierWavePhase,
    pub default_target_host: Option<String>,
    pub progress: Arc<ProbeProgressTracker>,
    /// Optional shared mid-run steering registry for cross-slice deltas & local spin warnings.
    pub steering_registry: Option<Arc<FocusSteeringRegistry>>,
    /// Identifier of this active worker slot (used for self-exclusion / self-steering).
    pub slot_id: Option<String>,
    /// Monotonic wall-clock start instant for accurate elapsed time stamping.
    pub started_at: Option<std::time::Instant>,
}

/// Progress-driven budget auto-extension state shared between a cold probe's runtime guard
/// and its outer dynamic wall-clock timeout watcher.
pub struct ProbeExtensionState {
    pub extension_steps: usize,
    pub extension_timeout_secs: u64,
    pub max_extensions: u8,
    pub extensions_granted: AtomicU8,
    pub gains_at_last_check: AtomicUsize,
    pub shared_deadline_secs: Arc<AtomicU64>,
    pub progress: Arc<ProbeProgressTracker>,
}

impl ProbeExtensionState {
    pub fn new(
        initial_wall_secs: u64,
        extension_steps: usize,
        extension_timeout_secs: u64,
        max_extensions: u8,
        progress: Arc<ProbeProgressTracker>,
    ) -> Self {
        Self {
            extension_steps,
            extension_timeout_secs,
            max_extensions,
            extensions_granted: AtomicU8::new(0),
            gains_at_last_check: AtomicUsize::new(0),
            shared_deadline_secs: Arc::new(AtomicU64::new(initial_wall_secs)),
            progress,
        }
    }

    pub fn granted_count(&self) -> u8 {
        self.extensions_granted.load(Ordering::SeqCst)
    }

    /// Attempts to grant one budget extension if objective `M14` gains occurred since the
    /// previous boundary check and `extensions_granted < max_extensions`.
    pub fn try_extend(&self) -> Option<(usize, u64)> {
        let granted = self.extensions_granted.load(Ordering::SeqCst);
        if granted >= self.max_extensions {
            return None;
        }
        let current_gains = self.progress.total_gains();
        let prev_gains = self.gains_at_last_check.load(Ordering::SeqCst);
        if current_gains <= prev_gains {
            return None;
        }
        if self
            .extensions_granted
            .compare_exchange(granted, granted + 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        self.gains_at_last_check
            .store(current_gains, Ordering::SeqCst);
        let new_wall = self
            .shared_deadline_secs
            .fetch_add(self.extension_timeout_secs, Ordering::SeqCst)
            .saturating_add(self.extension_timeout_secs);
        Some((self.extension_steps, new_wall))
    }
}

/// RAII ephemeral worker `$PWD` directory isolated under `<base>/.qioqio/worker_scratch/worker-<id>`
/// or `<base>/.qioqio/worker_scratch/lane-<safe_tag>`.
/// Automatically deleted when the cold worker completes so free-text scratch files never leak,
/// while leaving any configured persistent `shared_workspace` untouched across rounds.
pub struct IsolatedWorkerDir {
    path: PathBuf,
    shared_workspace: Option<PathBuf>,
    cleanup: bool,
}

fn sanitize_worker_tag(raw: &str) -> String {
    let safe: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if safe.is_empty() {
        "default".to_owned()
    } else {
        safe
    }
}

impl IsolatedWorkerDir {
    pub fn create(base_dir: &Path, worker_tag: &str) -> std::io::Result<Self> {
        let safe_tag = sanitize_worker_tag(worker_tag);
        let path = base_dir
            .join(DEFAULT_WORKER_SCRATCH_DIR_REL)
            .join(format!("worker-{safe_tag}"));
        std::fs::create_dir_all(&path)?;
        Ok(Self {
            path,
            shared_workspace: None,
            cleanup: true,
        })
    }

    /// Creates a non-clobbering per-worker scratch lane under
    /// `<base_dir>/.qioqio/worker_scratch/lane-<safe_tag>/` while retaining an optional pointer
    /// to a persistent cross-round `shared_workspace` (which is NEVER deleted on drop).
    pub fn create_lane(
        base_dir: &Path,
        lane_tag: &str,
        shared_workspace: Option<PathBuf>,
    ) -> std::io::Result<Self> {
        let safe_tag = sanitize_worker_tag(lane_tag);
        let path = base_dir
            .join(DEFAULT_WORKER_SCRATCH_DIR_REL)
            .join(format!("lane-{safe_tag}"));
        std::fs::create_dir_all(&path)?;
        Ok(Self {
            path,
            shared_workspace,
            cleanup: true,
        })
    }

    pub fn passthrough(existing: PathBuf) -> Self {
        Self {
            path: existing,
            shared_workspace: None,
            cleanup: false,
        }
    }

    pub fn passthrough_with_shared(existing: PathBuf, shared_workspace: Option<PathBuf>) -> Self {
        Self {
            path: existing,
            shared_workspace,
            cleanup: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn shared_workspace(&self) -> Option<&Path> {
        self.shared_workspace.as_deref()
    }

    pub fn is_ephemeral(&self) -> bool {
        self.cleanup
    }
}

impl Drop for IsolatedWorkerDir {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// RAII scope granting a cold worker session explicit read/write paths and revoking them on drop.
pub(crate) struct ProbeSessionGrants(qioqio_core::SessionId);

impl ProbeSessionGrants {
    #[allow(dead_code)]
    pub(crate) fn install(
        parent_session_id: &qioqio_core::SessionId,
        probe_sid: qioqio_core::SessionId,
        workspace_root: &Path,
        artifacts_dir: Option<&Path>,
        worker_cwd: &Path,
    ) -> Self {
        Self::install_with_shared_workspace(
            parent_session_id,
            probe_sid,
            workspace_root,
            artifacts_dir,
            worker_cwd,
            None,
            false,
        )
    }

    pub(crate) fn install_with_shared_workspace(
        parent_session_id: &qioqio_core::SessionId,
        probe_sid: qioqio_core::SessionId,
        workspace_root: &Path,
        artifacts_dir: Option<&Path>,
        worker_cwd: &Path,
        shared_workspace: Option<&Path>,
        read_only: bool,
    ) -> Self {
        let mut parent_reads =
            qioqio_tools::explicit_read_grants::list_session_read_grants(parent_session_id);
        parent_reads.push(workspace_root.to_path_buf());
        if let Some(dir) = artifacts_dir {
            parent_reads.push(dir.to_path_buf());
        }
        if let Some(shared) = shared_workspace {
            parent_reads.push(shared.to_path_buf());
        }
        qioqio_tools::explicit_read_grants::grant_session_read_paths(&probe_sid, parent_reads);
        let mut parent_writes =
            qioqio_tools::approved_write_scope::list_session_writable_roots(parent_session_id);
        parent_writes.push(worker_cwd.to_path_buf());
        if !read_only
            && let Some(shared) = shared_workspace
        {
            parent_writes.push(shared.to_path_buf());
        }
        qioqio_tools::approved_write_scope::grant_session_writable_roots(&probe_sid, parent_writes);
        Self(probe_sid)
    }
}

impl Drop for ProbeSessionGrants {
    fn drop(&mut self) {
        qioqio_tools::explicit_read_grants::clear_session_read_grants(&self.0);
        qioqio_tools::approved_write_scope::clear_session_writable_roots(&self.0);
    }
}

/// Renders the stateless `<frontier_probe_slice>` dynamic work order for a single
/// `(surface_key, dimension)` probe without leaking global history or parent turns.
pub fn render_probe_slice_prompt(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    iron_rules: &[String],
    max_steps: usize,
) -> String {
    render_probe_slice_prompt_with_facts(cell, active_assets, &[], iron_rules, max_steps)
}

pub fn render_probe_slice_prompt_with_facts(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
) -> String {
    render_probe_slice_prompt_with_budget(
        cell,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        DEFAULT_MAX_PROBE_SLICE_BYTES,
    )
}

pub fn render_probe_slice_prompt_with_budget(
    cell: &FrontierCell,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    render_probe_slice_prompt_for_phase(
        cell,
        FrontierWavePhase::BreadthFirst,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        max_slice_chars,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_probe_slice_prompt_for_phase(
    cell: &FrontierCell,
    phase: FrontierWavePhase,
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    render_probe_slice_prompt_with_invariants(
        cell,
        phase,
        &[],
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        max_slice_chars,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_probe_slice_prompt_with_invariants(
    cell: &FrontierCell,
    phase: FrontierWavePhase,
    invariants: &[ProtocolInvariant],
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
) -> String {
    render_probe_slice_prompt_with_workdir(
        cell,
        phase,
        invariants,
        active_assets,
        core_facts,
        iron_rules,
        max_steps,
        max_slice_chars,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn render_probe_slice_prompt_with_workdir(
    cell: &FrontierCell,
    phase: FrontierWavePhase,
    invariants: &[ProtocolInvariant],
    active_assets: &[AssetLeaseRecord],
    core_facts: &[String],
    iron_rules: &[String],
    max_steps: usize,
    max_slice_chars: usize,
    work_dir: Option<&Path>,
) -> String {
    render_probe_slice_structured(SliceProjectionInput {
        cell,
        phase,
        mission_context: None,
        invariants,
        active_assets,
        artifacts: &[],
        prior_invocations: &[],
        evidence: &[],
        curations: &[],
        fallback_core_facts: core_facts,
        iron_rules,
        max_steps,
        work_dir,
        artifacts_dir: None,
        active_sibling_slots: Vec::new(),
        config: SliceProjectionConfig {
            max_slice_bytes: max_slice_chars.max(256),
            ..SliceProjectionConfig::default()
        },
    })
}
