//! Typed reflection proposal schema and 4-layer deterministic safety/anti-overfit/sim gate.
//!
//! Ensures the Async AI Reflector can NEVER emit raw arbitrary file overwrites, hardcoded
//! single-target IP/UUID/path overfitting, malformed YAML/regexes, or trigger patches that
//! increase cross-domain false positives in `imprint_sim`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, bail};
use qioqio_plugins::m02_progressive_skills::{SkillImprintSpec, compile_skill_imprints, parse_skill_md};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::interactive::distill::validate_skill_name;
use crate::policy::SecretRedactor;
use super::imprint_sim::{
    CorpusEpisodeSpec, ImprintSimReport, SimComparison, SimGateVerdict, compare_sim_reports,
    simulate_corpus,
};

pub const MAX_IMPRINT_BODY_BYTES: usize = 1_600;
pub const MAX_IMPRINT_BODY_LINES: usize = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    ReusableNotes,
    TriggerPatches,
    NewImprints,
    SkillPatches,
    ResourceGaps,
    TuningSuggestions,
}

impl ProposalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReusableNotes => "reusable_notes",
            Self::TriggerPatches => "trigger_patches",
            Self::NewImprints => "new_imprints",
            Self::SkillPatches => "skill_patches",
            Self::ResourceGaps => "resource_gaps",
            Self::TuningSuggestions => "tuning_suggestions",
        }
    }
}

/// Parses `--kinds` values into a normalized set (empty set means all kinds allowed).
pub fn parse_proposal_kinds(raw: &[String]) -> Result<BTreeSet<ProposalKind>> {
    let mut out = BTreeSet::new();
    for item in raw {
        for part in item.split(',') {
            let token = part.trim().to_ascii_lowercase();
            if token.is_empty() {
                continue;
            }
            match token.as_str() {
                "all" | "*" => return Ok(BTreeSet::new()),
                "reusable_notes" | "reusable-notes" | "notes" => {
                    out.insert(ProposalKind::ReusableNotes);
                }
                "trigger_patches" | "trigger-patches" | "triggers" => {
                    out.insert(ProposalKind::TriggerPatches);
                }
                "new_imprints" | "new-imprints" | "imprints" => {
                    out.insert(ProposalKind::NewImprints);
                }
                "skill_patches" | "skill-patches" | "skills" => {
                    out.insert(ProposalKind::SkillPatches);
                }
                "resource_gaps" | "resource-gaps" | "resources" => {
                    out.insert(ProposalKind::ResourceGaps);
                }
                "tuning_suggestions" | "tuning-suggestions" | "tuning" => {
                    out.insert(ProposalKind::TuningSuggestions);
                }
                other => {
                    bail!(
                        "unknown reflect proposal kind '{}'; expected one of: reusable_notes, trigger_patches, new_imprints, skill_patches, resource_gaps, tuning_suggestions, all",
                        other
                    );
                }
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub struct ValidationOptions {
    /// When `true` (default), enforces `SecretRedactor` + `lint_anti_overfit` (private IPv4,
    /// ephemeral UUID, session paths). Set `false` when correlated tasks need concrete details.
    pub sanitize_gate_enabled: bool,
    /// When non-empty, only proposals whose kind is in this set are accepted.
    pub allowed_kinds: BTreeSet<ProposalKind>,
}

impl Default for ValidationOptions {
    fn default() -> Self {
        Self {
            sanitize_gate_enabled: true,
            allowed_kinds: BTreeSet::new(),
        }
    }
}

impl ValidationOptions {
    pub fn allows(&self, kind: ProposalKind) -> bool {
        self.allowed_kinds.is_empty() || self.allowed_kinds.contains(&kind)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReflectionProposalBundle {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub reusable_notes: Vec<ReusableNoteProposal>,
    #[serde(default)]
    pub trigger_patches: Vec<ImprintOverlayProposal>,
    #[serde(default)]
    pub new_imprints: Vec<ImprintOverlayProposal>,
    #[serde(default)]
    pub skill_patches: Vec<SkillOverlayProposal>,
    #[serde(default)]
    pub resource_gaps: Vec<ResourceGapProposal>,
    #[serde(default)]
    pub tuning_suggestions: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReusableNoteProposal {
    pub proposal_id: String,
    /// Target reuse bucket slug (e.g. "global_env" or a task-category slug).
    pub scope: String,
    pub title: String,
    #[serde(default)]
    pub rationale: String,
    /// Untruncated markdown content preserved verbatim (subject to optional sanitize gate).
    pub markdown: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImprintOverlayProposal {
    pub proposal_id: String,
    pub target_skill: String,
    pub rationale: String,
    pub imprint: SkillImprintSpec,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkillOverlayProposal {
    pub proposal_id: String,
    pub skill_name: String,
    pub rationale: String,
    pub markdown: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResourceGapProposal {
    pub proposal_id: String,
    pub target_skill: String,
    pub reference_slug: String,
    pub rationale: String,
    pub markdown: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RejectedProposal {
    pub proposal_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidatedReflectionOutcome {
    pub accepted: ReflectionProposalBundle,
    pub rejected: Vec<RejectedProposal>,
    pub sim_comparison: Option<SimComparison>,
}

fn re_private_ipv4() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\b(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3})\b")
            .expect("private ip regex")
    })
}

fn re_ephemeral_uuid() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
            .expect("uuid regex")
    })
}

fn re_session_path() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?:/\.qioqio/(?:sessions|worker_scratch)/[^\s'"`]+|/tmp/qioqio-[^\s'"`]+)"#)
            .expect("session path regex")
    })
}

/// Anti-overfit static lint: rejects single-run target IPs, ephemeral UUIDs, and session paths.
pub fn lint_anti_overfit(text: &str) -> Result<(), String> {
    if let Some(m) = re_private_ipv4().find(text) {
        return Err(format!(
            "anti-overfit violation: hardcoded private IP '{}'",
            m.as_str()
        ));
    }
    if let Some(m) = re_ephemeral_uuid().find(text) {
        return Err(format!(
            "anti-overfit violation: ephemeral UUID literal '{}'",
            m.as_str()
        ));
    }
    if let Some(m) = re_session_path().find(text) {
        return Err(format!(
            "anti-overfit violation: ephemeral session path '{}'",
            m.as_str()
        ));
    }
    Ok(())
}

fn validate_slug(raw: &str) -> Result<String, String> {
    validate_skill_name(raw).map_err(|e| e.to_string())
}

fn maybe_sanitize(
    text: &str,
    redactor: &SecretRedactor,
    sanitize_gate_enabled: bool,
) -> Result<String, String> {
    if !sanitize_gate_enabled {
        return Ok(text.to_owned());
    }
    let clean = redactor.redact_str(text);
    lint_anti_overfit(&clean)?;
    Ok(clean)
}

fn validate_single_reusable_note(
    prop: &ReusableNoteProposal,
    redactor: &SecretRedactor,
    sanitize_gate_enabled: bool,
) -> Result<ReusableNoteProposal, String> {
    validate_slug(&prop.scope)?;
    if prop.title.trim().is_empty() {
        return Err("reusable note title is empty".to_owned());
    }
    if prop.markdown.trim().is_empty() {
        return Err("reusable note markdown is empty".to_owned());
    }
    let clean_title = maybe_sanitize(&prop.title, redactor, sanitize_gate_enabled)?;
    let clean_rationale = maybe_sanitize(&prop.rationale, redactor, sanitize_gate_enabled)?;
    let clean_md = maybe_sanitize(&prop.markdown, redactor, sanitize_gate_enabled)?;
    let mut cleaned = prop.clone();
    cleaned.title = clean_title;
    cleaned.rationale = clean_rationale;
    cleaned.markdown = clean_md;
    Ok(cleaned)
}

fn validate_single_imprint(
    prop: &ImprintOverlayProposal,
    redactor: &SecretRedactor,
    sanitize_gate_enabled: bool,
) -> Result<ImprintOverlayProposal, String> {
    validate_slug(&prop.target_skill)?;
    validate_slug(&prop.imprint.id)?;
    if prop.imprint.body.trim().is_empty() {
        return Err("imprint body is empty".to_owned());
    }
    if prop.imprint.body.len() > MAX_IMPRINT_BODY_BYTES {
        return Err(format!(
            "imprint body exceeds {}B budget ({}B)",
            MAX_IMPRINT_BODY_BYTES,
            prop.imprint.body.len()
        ));
    }
    if prop.imprint.body.lines().count() > MAX_IMPRINT_BODY_LINES {
        return Err(format!(
            "imprint body exceeds {} lines",
            MAX_IMPRINT_BODY_LINES
        ));
    }
    let clean_body = maybe_sanitize(&prop.imprint.body, redactor, sanitize_gate_enabled)?;

    // Ensure every declared regex compiles cleanly via the real M02 compiler.
    let mut cleaned = prop.clone();
    cleaned.imprint.body = clean_body;
    let compiled = compile_skill_imprints(&cleaned.target_skill, std::slice::from_ref(&cleaned.imprint));
    if compiled.is_empty() {
        return Err("imprint failed M02 compilation (invalid regex or empty spec)".to_owned());
    }
    if let Some(ref pat) = cleaned.imprint.require_context_regex {
        Regex::new(pat).map_err(|e| format!("invalid require_context_regex: {e}"))?;
    }
    if let Some(ref pat) = cleaned.imprint.cancel_on_args_regex {
        Regex::new(pat).map_err(|e| format!("invalid cancel_on_args_regex: {e}"))?;
    }
    if let Some(ref pat) = cleaned.imprint.suppress_on_history_regex {
        Regex::new(pat).map_err(|e| format!("invalid suppress_on_history_regex: {e}"))?;
    }
    Ok(cleaned)
}

fn validate_single_skill(
    prop: &SkillOverlayProposal,
    redactor: &SecretRedactor,
    sanitize_gate_enabled: bool,
) -> Result<SkillOverlayProposal, String> {
    validate_slug(&prop.skill_name)?;
    let clean_md = maybe_sanitize(&prop.markdown, redactor, sanitize_gate_enabled)?;
    let (fm, body) = parse_skill_md(&clean_md).map_err(|e| format!("invalid SKILL.md: {e}"))?;
    if fm.name != prop.skill_name {
        return Err(format!(
            "frontmatter name '{}' does not match proposal skill_name '{}'",
            fm.name, prop.skill_name
        ));
    }
    if body.trim().is_empty() {
        return Err("SKILL.md body is empty".to_owned());
    }
    let mut cleaned = prop.clone();
    cleaned.markdown = clean_md;
    Ok(cleaned)
}

fn validate_single_resource(
    prop: &ResourceGapProposal,
    redactor: &SecretRedactor,
    sanitize_gate_enabled: bool,
) -> Result<ResourceGapProposal, String> {
    validate_slug(&prop.target_skill)?;
    validate_slug(&prop.reference_slug)?;
    if prop.markdown.trim().is_empty() {
        return Err("resource reference markdown is empty".to_owned());
    }
    let clean_md = maybe_sanitize(&prop.markdown, redactor, sanitize_gate_enabled)?;
    let mut cleaned = prop.clone();
    cleaned.markdown = clean_md;
    Ok(cleaned)
}

/// Runs all 4 deterministic gates (schema/compile + sanitizer + anti-overfit + M02 replay sim)
/// against a candidate `ReflectionProposalBundle` using default options.
pub fn validate_proposal_bundle(
    raw: &ReflectionProposalBundle,
    episodes: &[CorpusEpisodeSpec],
    skill_roots: &[PathBuf],
    existing_overlay_roots: &[PathBuf],
    skill_filter: &[String],
    baseline_sim: &ImprintSimReport,
) -> Result<ValidatedReflectionOutcome> {
    validate_proposal_bundle_with_options(
        raw,
        episodes,
        skill_roots,
        existing_overlay_roots,
        skill_filter,
        baseline_sim,
        &ValidationOptions::default(),
    )
}

/// Runs deterministic validation against a candidate `ReflectionProposalBundle` with configurable
/// sanitization gate and proposal-kind filtering.
pub fn validate_proposal_bundle_with_options(
    raw: &ReflectionProposalBundle,
    episodes: &[CorpusEpisodeSpec],
    skill_roots: &[PathBuf],
    existing_overlay_roots: &[PathBuf],
    skill_filter: &[String],
    baseline_sim: &ImprintSimReport,
    options: &ValidationOptions,
) -> Result<ValidatedReflectionOutcome> {
    let redactor = SecretRedactor::from_profile(&qioqio_profiles::ProfileConfig::default(), Vec::new());
    let sanitize = options.sanitize_gate_enabled;

    let summary = if sanitize {
        redactor.redact_str(&raw.summary)
    } else {
        raw.summary.clone()
    };
    let tuning_suggestions = if options.allows(ProposalKind::TuningSuggestions) {
        raw.tuning_suggestions
            .iter()
            .map(|s| {
                if sanitize {
                    redactor.redact_str(s)
                } else {
                    s.clone()
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut accepted = ReflectionProposalBundle {
        summary,
        tuning_suggestions,
        ..ReflectionProposalBundle::default()
    };
    let mut rejected = Vec::new();

    // 1. Validate static schema, optional sanitizer/anti-overfit lint per allowed proposal kind.
    if options.allows(ProposalKind::ReusableNotes) {
        for p in &raw.reusable_notes {
            match validate_single_reusable_note(p, &redactor, sanitize) {
                Ok(ok) => accepted.reusable_notes.push(ok),
                Err(reason) => rejected.push(RejectedProposal {
                    proposal_id: p.proposal_id.clone(),
                    reason,
                }),
            }
        }
    }

    let mut candidate_imprints = Vec::new();
    if options.allows(ProposalKind::TriggerPatches) {
        for p in &raw.trigger_patches {
            match validate_single_imprint(p, &redactor, sanitize) {
                Ok(ok) => candidate_imprints.push((true, ok)),
                Err(reason) => rejected.push(RejectedProposal {
                    proposal_id: p.proposal_id.clone(),
                    reason,
                }),
            }
        }
    }
    if options.allows(ProposalKind::NewImprints) {
        for p in &raw.new_imprints {
            match validate_single_imprint(p, &redactor, sanitize) {
                Ok(ok) => candidate_imprints.push((false, ok)),
                Err(reason) => rejected.push(RejectedProposal {
                    proposal_id: p.proposal_id.clone(),
                    reason,
                }),
            }
        }
    }
    if options.allows(ProposalKind::SkillPatches) {
        for p in &raw.skill_patches {
            match validate_single_skill(p, &redactor, sanitize) {
                Ok(ok) => accepted.skill_patches.push(ok),
                Err(reason) => rejected.push(RejectedProposal {
                    proposal_id: p.proposal_id.clone(),
                    reason,
                }),
            }
        }
    }
    if options.allows(ProposalKind::ResourceGaps) {
        for p in &raw.resource_gaps {
            match validate_single_resource(p, &redactor, sanitize) {
                Ok(ok) => accepted.resource_gaps.push(ok),
                Err(reason) => rejected.push(RejectedProposal {
                    proposal_id: p.proposal_id.clone(),
                    reason,
                }),
            }
        }
    }

    // 2. Deterministic M02 replay gate: test each candidate imprint individually in a temp
    //    isolated overlay so one noisy card never poisons valid siblings.
    let mut final_sim_cmp = None;
    if !candidate_imprints.is_empty() && !episodes.is_empty() {
        let mut surviving: Vec<(bool, ImprintOverlayProposal)> = Vec::new();
        for (is_patch, prop) in candidate_imprints {
            let tmp_dir = temp_sim_overlay_dir(&prop.proposal_id);
            let write_ok = stage_imprints_to_dir(&tmp_dir, std::slice::from_ref(&prop));
            let gate_res = if let Err(err) = write_ok {
                Err(format!("failed to stage overlay for sim: {err}"))
            } else {
                let mut overlays = vec![tmp_dir.clone()];
                overlays.extend(existing_overlay_roots.iter().cloned());
                match simulate_corpus(episodes, skill_roots, &overlays, skill_filter) {
                    Ok(cand_rep) => {
                        let cmp = compare_sim_reports(baseline_sim, &cand_rep);
                        if cmp.verdict == SimGateVerdict::Pass {
                            Ok(cmp)
                        } else {
                            Err(format!(
                                "imprint_sim rejected ({:?}): {}",
                                cmp.verdict,
                                cmp.diagnostics.join("; ")
                            ))
                        }
                    }
                    Err(err) => Err(format!("imprint_sim error: {err}")),
                }
            };
            let _ = std::fs::remove_dir_all(&tmp_dir);
            match gate_res {
                Ok(cmp) => {
                    final_sim_cmp = Some(cmp);
                    surviving.push((is_patch, prop));
                }
                Err(reason) => rejected.push(RejectedProposal {
                    proposal_id: prop.proposal_id,
                    reason,
                }),
            }
        }
        // Combined simulation check over all surviving imprints together.
        if surviving.len() > 1 {
            let tmp_all = temp_sim_overlay_dir("combined");
            let all_props: Vec<ImprintOverlayProposal> =
                surviving.iter().map(|(_, p)| p.clone()).collect();
            if stage_imprints_to_dir(&tmp_all, &all_props).is_ok() {
                let mut overlays = vec![tmp_all.clone()];
                overlays.extend(existing_overlay_roots.iter().cloned());
                if let Ok(comb_rep) = simulate_corpus(episodes, skill_roots, &overlays, skill_filter) {
                    final_sim_cmp = Some(compare_sim_reports(baseline_sim, &comb_rep));
                }
            }
            let _ = std::fs::remove_dir_all(&tmp_all);
        }
        for (is_patch, prop) in surviving {
            if is_patch {
                accepted.trigger_patches.push(prop);
            } else {
                accepted.new_imprints.push(prop);
            }
        }
    } else {
        for (is_patch, prop) in candidate_imprints {
            if is_patch {
                accepted.trigger_patches.push(prop);
            } else {
                accepted.new_imprints.push(prop);
            }
        }
    }

    Ok(ValidatedReflectionOutcome {
        accepted,
        rejected,
        sim_comparison: final_sim_cmp,
    })
}

fn temp_sim_overlay_dir(tag: &str) -> PathBuf {
    let safe: String = tag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(24)
        .collect();
    std::env::temp_dir().join(format!(
        "qioqio-reflect-sim-{safe}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

/// Renders one `SkillImprintSpec` into canonical YAML `{ imprints: [ ... ] }`.
pub fn render_imprint_overlay_yaml(spec: &SkillImprintSpec) -> Result<String> {
    #[derive(Serialize)]
    struct Wrapped<'a> {
        imprints: [&'a SkillImprintSpec; 1],
    }
    Ok(yaml_serde::to_string(&Wrapped { imprints: [spec] })?)
}

pub fn stage_imprints_to_dir(overlay_root: &Path, props: &[ImprintOverlayProposal]) -> Result<()> {
    for prop in props {
        let dir = overlay_root.join(&prop.target_skill).join("imprints");
        std::fs::create_dir_all(&dir)?;
        let file = dir.join(format!("{}.yaml", prop.imprint.id));
        let yaml = render_imprint_overlay_yaml(&prop.imprint)?;
        std::fs::write(file, yaml)?;
    }
    Ok(())
}
