//! Budget-reserved, non-truncatable `<frontier_probe_slice>` projection, ephemeral worker
//! `$PWD` isolation RAII guard, and progress-driven auto-extension state for `M11::FrontierPump`.
//!
//! Guarantees:
//! 1. Header + trailing JSON output contract are rendered FIRST and their exact byte length is
//!    reserved before filling context sections — the trailing JSON contract is NEVER truncated.
//! 2. ALL active `Deliverable`s, live health-checked `AssetLeaseRecord`s, and shared read-only
//!    `ArtifactRecord`s are pinned before lower-tier evidence.
//! 3. `ProtocolInvariant`s are filtered to `Global` + matching `ServiceHost` and ranked by
//!    `(exact host match > priority > newest updated_at)` with zero alphabetical `truncate(10)`.
//! 4. `EvidenceRecord`s are recalled in strict 5-tier relevance order preserving up to
//!    `evidence_clip_chars` (default `480`) chars plus `spill_path` pointers.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use qioqio_core::BlackboardStore;

use crate::m14_frontier_ledger::artifacts::ArtifactRecord;
use crate::m14_frontier_ledger::carrier::{ArtifactAliasIndex, same_carrier_surface};
use crate::m14_frontier_ledger::curation::{
    DEFAULT_SLICE_CURATION_LIMIT, LedgerCurationRecord, cell_merged_aliases,
    format_curation_summary,
};
use crate::m14_frontier_ledger::dimensions::{AnalysisAspect, extract_target_host, hosts_match};
use crate::m14_frontier_ledger::governance::AssetLeaseRecord;
use crate::m14_frontier_ledger::lease_host::DetachedLeaseManager;
use crate::m14_frontier_ledger::ledger::{
    EvidenceKind, EvidenceRecord, InvariantScope, ProtocolInvariant, ReopenScope,
};
use crate::m14_frontier_ledger::matrix::{
    FrontierCell, FrontierCellState, FrontierTrust, FrontierUpdateKind,
};
use crate::m14_frontier_ledger::policy::{
    FrontierWavePhase, ProbeDisposition, cell_tried_scope_keys, normalize_surface_identity,
};
use crate::m14_frontier_ledger::provenance::PriorInvocationRecord;
use crate::state_bridge::consts::{
    DEFAULT_WORKER_SCRATCH_DIR_REL, ENV_ARTIFACTS_DIR, ENV_FRONTIER_SINK,
};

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
}

impl Default for SliceProjectionConfig {
    fn default() -> Self {
        Self {
            max_slice_bytes: DEFAULT_MAX_PROBE_SLICE_BYTES,
            max_mission_context_chars: DEFAULT_MISSION_CONTEXT_MAX_CHARS,
            evidence_clip_chars: DEFAULT_EVIDENCE_CLIP_CHARS,
            max_invariants: DEFAULT_SLICE_MAX_INVARIANTS,
            max_assets: DEFAULT_SLICE_MAX_ASSETS,
            max_artifacts: DEFAULT_SLICE_MAX_ARTIFACTS,
            max_prior_invocations: DEFAULT_SLICE_MAX_PRIOR_INVOCATIONS,
            max_evidence_items: DEFAULT_SLICE_MAX_EVIDENCE,
        }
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
    pub config: SliceProjectionConfig,
}

fn clip_chars(raw: &str, max_chars: usize) -> String {
    let mut chars = raw.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn format_evidence_entry(rec: &EvidenceRecord, clip_len: usize) -> String {
    let raw = serde_json::to_string(&rec.value).unwrap_or_else(|_| "null".to_owned());
    let clipped = clip_chars(&raw, clip_len);
    let target = rec
        .target_surface
        .as_deref()
        .map(|t| format!(" on {t}"))
        .unwrap_or_default();
    let spill = rec
        .spill_path
        .as_deref()
        .map(|p| format!(" spill={p}"))
        .unwrap_or_default();
    format!(
        "  - [{}] {}{} (ev:{}{}): {}",
        rec.kind.as_str(),
        rec.key,
        target,
        rec.evidence_event_id,
        spill,
        clipped
    )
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
        let same_host = match (cell_host, rec_host.as_deref()) {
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

fn push_section_within_budget(
    sections: &mut Vec<String>,
    remaining_bytes: &mut usize,
    header_line: &str,
    item_lines: &[String],
) {
    if item_lines.is_empty() {
        return;
    }
    let needed_hdr = header_line.len() + 1;
    if *remaining_bytes <= needed_hdr {
        return;
    }
    let mut block = Vec::new();
    let mut used = needed_hdr;
    block.push(header_line.to_owned());
    let mut added_any = false;
    for line in item_lines {
        let cost = line.len() + 1;
        if used + cost <= *remaining_bytes {
            block.push(line.clone());
            used += cost;
            added_any = true;
        } else {
            break;
        }
    }
    if added_any {
        *remaining_bytes = remaining_bytes.saturating_sub(used);
        sections.push(block.join("\n"));
    }
}

/// Renders a strictly budget-reserved `<frontier_probe_slice>` prompt whose target header and
/// trailing JSON output schema contract are NEVER truncated.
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
    let mut header_lines = vec![
        "<frontier_probe_slice>".to_owned(),
        format!("surface_key: {}", cell.surface_key),
        format!("aspect: {}", cell.dimension),
    ];
    if !bundled_cells.is_empty() {
        let mut aspects: BTreeSet<AnalysisAspect> = BTreeSet::new();
        for c in std::iter::once(input.cell).chain(bundled_cells.iter()) {
            let aspect = c
                .canonical_dimension
                .unwrap_or_else(|| AnalysisAspect::from_raw(&c.dimension).0);
            aspects.insert(aspect);
        }
        let labels: Vec<&str> = aspects.into_iter().map(AnalysisAspect::as_str).collect();
        header_lines.push(format!("bundled_aspects: {}", labels.join(", ")));
    }
    if !cell.intent_tags.is_empty() {
        let tags: Vec<&str> = cell
            .intent_tags
            .iter()
            .map(crate::m14_frontier_ledger::ShortToken::as_str)
            .collect();
        header_lines.push(format!("intent_tags: {}", tags.join(", ")));
    }
    if !cell.sub_anchors.is_empty() {
        let anchors: Vec<&str> = cell
            .sub_anchors
            .iter()
            .map(crate::m14_frontier_ledger::ShortToken::as_str)
            .collect();
        header_lines.push(format!("sub_anchors: {}", anchors.join(", ")));
    }
    let mut merged_aliases = cell_merged_aliases(input.cell);
    for sib in bundled_cells {
        for alias in cell_merged_aliases(sib) {
            if !merged_aliases.iter().any(|a| a.eq_ignore_ascii_case(&alias)) {
                merged_aliases.push(alias);
            }
        }
    }
    if !merged_aliases.is_empty() {
        header_lines.push(format!(
            "merged_aliases: {} [by:synthesizer — use canonical surface_key above]",
            merged_aliases.join(", ")
        ));
    }
    header_lines.push(format!("wave_phase: {}", input.phase.as_str()));
    if input.max_steps == 0 {
        header_lines.push("max_steps: unlimited (bounded by wall-clock soft wrap-up)".to_owned());
    } else {
        header_lines.push(format!("max_steps: {}", input.max_steps));
    }
    if let Some(dir) = input.work_dir {
        header_lines.push(format!(
            "work_dir: {} (ephemeral isolated cwd for this probe; do not invent /workspace)",
            dir.display()
        ));
    }
    if let Some(art_dir) = input.artifacts_dir {
        header_lines.push(format!(
            "artifacts_dir: {} (shared read-only $QIOQIO_ARTIFACTS_DIR persisted across waves)",
            art_dir.display()
        ));
    }
    let reopen_reason = match &cell.state {
        FrontierCellState::ReopenCandidate { reason, .. } => Some(reason.as_str()),
        _ => cell.reopen_reason.as_deref(),
    };
    if let Some(reason) = reopen_reason {
        header_lines.push(format!("reopen_reason: {reason}"));
    }
    if !cell.tried_scopes.is_empty() {
        let total_tried = cell.tried_scopes.len();
        let tried_hdr = if total_tried > 8 {
            format!("already_tried_scopes (newest 8 of {total_tried} — NEVER repeat any listed scope_key):")
        } else {
            "already_tried_scopes (NEVER repeat any listed scope_key):".to_owned()
        };
        header_lines.push(tried_hdr);
        for rec in cell.tried_scopes.iter().rev().take(8) {
            header_lines.push(format!(
                "  - {} (evidence_event_id={})",
                rec.scope_key, rec.evidence_event_id
            ));
        }
    } else {
        let fallback_scopes = cell_tried_scope_keys(cell);
        if !fallback_scopes.is_empty() {
            header_lines.push(format!(
                "prior_scopes_tested: {}",
                fallback_scopes.join(", ")
            ));
        }
    }

    let scope_rule = if input.phase == FrontierWavePhase::DeepeningRecall {
        "Phase 2 deepening: select a strictly distinct non-overlapping scope from already_tried_scopes. "
    } else {
        ""
    };
    let bundle_rule = if bundled_cells.is_empty() {
        ""
    } else {
        "Bundled aspects: your single returned outcome applies across ALL listed bundled_aspects; only return verified/hard_closed when all bundled aspects are settled. "
    };
    let k_verified = FrontierUpdateKind::Verified.as_str();
    let k_hard = FrontierUpdateKind::HardClosed.as_str();
    let k_scoped = FrontierUpdateKind::ScopedTried.as_str();
    let d_auth = ProbeDisposition::AuthRequired.as_str();
    let d_unreach = ProbeDisposition::Unreachable.as_str();
    let e_fact = EvidenceKind::VerifiedFact.as_str();
    let e_prim = EvidenceKind::InterestingPrimitive.as_str();
    let e_deliv = EvidenceKind::Deliverable.as_str();
    let r_cross = ReopenScope::CrossSurface.as_str();
    let t_inf = FrontierTrust::Inferred.as_str();
    let t_conf = FrontierTrust::Confirmed.as_str();
    let schema_json = super::frontier_pump_slice::probe_verdict_schema_compact();
    let footer = format!(
        "instructions: {scope_rule}{bundle_rule}Apply every protocol_invariant. Use the global overview above for two purposes: (1) reuse pinned_deliverables, shared_artifacts (${ENV_ARTIFACTS_DIR}), and verified_evidence instead of redoing completed work; (2) think broadly to connect current findings with other assets. Execution boundary: NEVER cross into parallel independent services/hosts (emit verified cross-asset leads as kind=\"{e_prim}\" + reopen_scope=\"{r_cross}\", and inferred candidate entries to ${ENV_FRONTIER_SINK} strictly with trust=\"{t_inf}\"—NEVER write unverified guesses as \"{e_fact}\" or \"{t_conf}\"); for same-host steps tightly coupled to live transient session state, prefer committing reusable scripts to ${ENV_ARTIFACTS_DIR} and registering live tunnel/proxy leases via ${ENV_FRONTIER_SINK} first, or verify the immediate next step within budget if inseparable. Stream discoveries/evidence/artifacts/leases to ${ENV_FRONTIER_SINK} in real time (objective sink gains keep active focus alive and enable budget escalation). Set disposition=\"{d_auth}\" if gated by privilege or \"{d_unreach}\" if unreachable. NEVER return {k_hard} on bounded samples or gateway/auth errors; return {k_scoped} with a concrete scope_key. Reserve kind=\"{e_deliv}\" ONLY when outcome=\"{k_verified}\" and a final mission deliverable is proven. Return ONLY a JSON object: {schema_json}.\n</frontier_probe_slice>"
    );

    let header = header_lines.join("\n");
    let reserved = header.len().saturating_add(footer.len()).saturating_add(2);
    let mut remaining_bytes = input.config.max_slice_bytes.saturating_sub(reserved);
    let mut middle_sections: Vec<String> = Vec::new();
    let clip_len = input.config.evidence_clip_chars.max(120);

    // 0. Pin the authoritative outer mission context (goal description + verification/submission
    //    contract) so cold workers never need to inspect parent logs to recover task objectives.
    if let Some(raw_ctx) = input.mission_context.map(str::trim).filter(|s| !s.is_empty()) {
        let clipped = clip_chars(raw_ctx, input.config.max_mission_context_chars.max(256));
        let ctx_lines: Vec<String> = clipped.lines().map(|l| format!("  {l}")).collect();
        push_section_within_budget(
            &mut middle_sections,
            &mut remaining_bytes,
            "mission_context (authoritative task goal & verification contract):",
            &ctx_lines,
        );
    }

    // 1. Pin ALL active Deliverables first so workers never repeat achieved objectives.
    let deliverable_lines: Vec<String> = input
        .evidence
        .iter()
        .filter(|e| e.kind == EvidenceKind::Deliverable)
        .map(|e| format_evidence_entry(e, clip_len))
        .collect();
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "pinned_deliverables (already achieved — do not redo):",
        &deliverable_lines,
    );

    // 2. Scoped & prioritized ProtocolInvariants (Global + matching ServiceHost).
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
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "protocol_invariants (verified target constraints):",
        &inv_lines,
    );

    // 2b. Pin iron rules right after protocol_invariants so large artifact/evidence lists
    //     cannot evict scope and safety boundaries under tight slice budgets.
    let rule_lines: Vec<String> = input
        .iron_rules
        .iter()
        .take(6)
        .map(|r| format!("  - {r}"))
        .collect();
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "iron_rules:",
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

    // 3. Live health-checked AssetLeases (preferring same-host / hostless first).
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
            format!("  - [{}] {} ({}{tgt}{listen})", asset.kind, asset.id, asset.handle)
        })
        .collect();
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
            "active_assets (live verified):",
            &asset_lines,
        );
    }

    // 4. Shared read-only Artifact index applicable to target host / global.
    let artifact_lines: Vec<String> = input
        .artifacts
        .iter()
        .filter(|art| match (&art.target_host, cell_host.as_deref()) {
            (Some(ah), Some(ch)) => hosts_match(ah, ch),
            (None, _) => true,
            (Some(_), None) => true,
        })
        .take(input.config.max_artifacts)
        .map(|art| {
            let host_note = art
                .target_host
                .as_deref()
                .map(|h| format!(" host={h}"))
                .unwrap_or_default();
            format!(
                "  - [{}] {} -> $QIOQIO_ARTIFACTS_DIR/{}{host_note} (ev:{}, {}B)",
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

    // 4b. Prior executed invocations on this surface (read-only provenance pointers + head slice).
    let invocation_lines: Vec<String> = input
        .prior_invocations
        .iter()
        .take(input.config.max_prior_invocations)
        .map(|inv| {
            let exit_lbl = inv
                .exit_code
                .map_or_else(|| "none".to_owned(), |c| c.to_string());
            let head = clip_chars(&inv.output_head_slice.head_excerpt, 160);
            format!(
                "  - [tool={} exit={} out={}B delta={}] ${ENV_ARTIFACTS_DIR}/{} (ev:{}): {}",
                inv.tool_name,
                exit_lbl,
                inv.output_byte_len,
                inv.yielded_ledger_delta,
                inv.payload_artifact_path,
                inv.output_head_slice.event_id,
                head
            )
        })
        .collect();
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "prior_invocations (executed on this surface — inspect/diff instead of repeating verbatim):",
        &invocation_lines,
    );

    // 5. Relevance-ranked Evidence recall (5 strict tiers) with fallback to legacy core_facts.
    let ranked_ev = rank_evidence_for_cell(
        cell,
        cell_host.as_deref(),
        input.artifacts,
        input.evidence,
        input.config.max_evidence_items,
    );
    let ev_lines: Vec<String> = if !ranked_ev.is_empty() {
        ranked_ev
            .iter()
            .map(|e| format_evidence_entry(e, clip_len))
            .collect()
    } else {
        input
            .fallback_core_facts
            .iter()
            .take(input.config.max_evidence_items)
            .map(|f| format!("  - {}", clip_chars(f, clip_len)))
            .collect()
    };
    push_section_within_budget(
        &mut middle_sections,
        &mut remaining_bytes,
        "verified_evidence:",
        &ev_lines,
    );

    if middle_sections.is_empty() {
        format!("{header}\n{footer}")
    } else {
        format!("{header}\n{}\n{footer}", middle_sections.join("\n"))
    }
}

/// Thread-safe objective progress counter updated in real time by per-step sink ingestion
/// inside a cold probe, driving automatic budget extensions on verified gains.
#[derive(Debug, Default)]
pub struct ProbeProgressTracker {
    gains: AtomicUsize,
    surfaces_discovered: AtomicUsize,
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

/// RAII ephemeral worker `$PWD` directory isolated under `<base>/.qioqio/worker_scratch/worker-<id>`.
/// Automatically deleted when the cold worker completes so free-text scratch files never leak.
pub struct IsolatedWorkerDir {
    path: PathBuf,
    cleanup: bool,
}

impl IsolatedWorkerDir {
    pub fn create(base_dir: &Path, worker_tag: &str) -> std::io::Result<Self> {
        let safe_tag: String = worker_tag
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .take(48)
            .collect();
        let path = base_dir
            .join(DEFAULT_WORKER_SCRATCH_DIR_REL)
            .join(format!("worker-{safe_tag}"));
        std::fs::create_dir_all(&path)?;
        Ok(Self {
            path,
            cleanup: true,
        })
    }

    pub fn passthrough(existing: PathBuf) -> Self {
        Self {
            path: existing,
            cleanup: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IsolatedWorkerDir {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}
