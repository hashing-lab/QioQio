//! Async out-of-band AI Reflector (`reflect run`).
//!
//! Consumes a compact deterministic [`CorpusDigest`], asks an LLM (configured via dedicated
//! `QIOQIO_REFLECT_LLM_*` or fallback provider) for strictly typed [`ReflectionProposalBundle`]
//! JSON, validates every proposal through the 4-layer gate (schema, sanitizer, anti-overfit,
//! and zero-token M02 `imprint_sim`), performs at most one bounded self-correction retry when
//! the gate rejects proposals, and atomically writes reviewable reports + unified diffs.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use qioqio_core::{ChatMessage, LlmProvider, LlmRequest, ReasoningEffort};
use qioqio_plugins::m02_progressive_skills::load_compiled_imprints_with_overlays;
use serde::{Deserialize, Serialize};

use crate::interactive::distill_patch::unified_diff;
use crate::interactive::skill_telemetry::{format_compact_stamp_utc, now_epoch_ms};
use super::digest::{
    CorpusDigest, build_corpus_digest, render_kb_gaps_md, render_reusable_assets_md,
    render_tuning_recommendations_md,
};
use super::imprint_sim::{CorpusEpisodeSpec, simulate_corpus};
use super::proposals::{
    ReflectionProposalBundle, ValidatedReflectionOutcome, render_imprint_overlay_yaml,
    validate_proposal_bundle,
};

#[derive(Clone, Debug)]
pub struct ReflectRunConfig {
    pub corpus_path: PathBuf,
    pub skill_roots: Vec<PathBuf>,
    pub overlay_roots: Vec<PathBuf>,
    pub skill_filter: Vec<String>,
    pub out_dir: PathBuf,
    pub model: String,
    pub max_self_correction_retries: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReflectRunArtifact {
    pub report_dir: PathBuf,
    pub report_md_path: PathBuf,
    pub proposals_json_path: PathBuf,
    pub kb_gaps_path: PathBuf,
    pub reusable_assets_path: PathBuf,
    pub tuning_recommendations_path: PathBuf,
    pub accepted_count: usize,
    pub rejected_count: usize,
    pub outcome: ValidatedReflectionOutcome,
}

const REFLECTOR_SYSTEM_PROMPT: &str = "\
You are an offline skill & trigger reflection engineer.
Analyze the deterministic execution digest and current M02 push-imprint inventory.
Output STRICTLY ONE valid JSON object matching this schema (no prose outside JSON):
{
  \"summary\": \"concise 2-4 sentence summary\",
  \"trigger_patches\": [
    {
      \"proposal_id\": \"tp_unique_slug\",
      \"target_skill\": \"existing_skill_name\",
      \"rationale\": \"why this trigger change improves recall without cross-domain FP\",
      \"imprint\": {
        \"id\": \"existing_imprint_id\",
        \"priority\": \"high\",
        \"decay_turns\": 1,
        \"cooldown_turns\": 6,
        \"max_fires_per_session\": 2,
        \"suppress_on_ledger_delta\": false,
        \"trigger\": {\"kind\": \"tool_call_outcome\", \"tool_names\": [\"bash_pty\"], \"args_regex\": \"...\", \"exit_codes\": [0, 1], \"empty_output\": true},
        \"require_context_regex\": null,
        \"cancel_on_args_regex\": null,
        \"body\": \"concise generalizable instructions (<= 25 lines, <= 1500 bytes)\"
      }
    }
  ],
  \"new_imprints\": [],
  \"skill_patches\": [
    {
      \"proposal_id\": \"sp_unique_slug\",
      \"skill_name\": \"new_or_overlay_skill_slug\",
      \"rationale\": \"why this reusable skill helps across multiple tasks\",
      \"markdown\": \"---\\nname: new_or_overlay_skill_slug\\ndescription: ...\\n---\\n# Title\\n...\"
    }
  ],
  \"resource_gaps\": [
    {
      \"proposal_id\": \"rg_unique_slug\",
      \"target_skill\": \"existing_skill_name\",
      \"reference_slug\": \"concise_topic_slug\",
      \"rationale\": \"fills recurring zero-hit local search gap\",
      \"markdown\": \"# Reference Note\\n...\"
    }
  ],
  \"tuning_suggestions\": [\"optional profile parameter suggestion\"]
}
Hard rules:
- NEVER hardcode private IP addresses, ephemeral task IDs, session paths, or secret/UUID literals.
- Keep every proposal generalizable across tasks and compact.
- Only propose trigger patches that improve recall WITHOUT increasing cross-domain false positives.";

fn extract_json_object(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Ok(trimmed.to_owned());
    }
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            return Ok(rest[..end].trim().to_owned());
        }
    }
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && end > start
    {
        return Ok(trimmed[start..=end].to_owned());
    }
    bail!("reflector LLM output did not contain a valid JSON object");
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn build_reflector_user_prompt(
    digest: &CorpusDigest,
    current_rules_json: &str,
    prior_rejections: Option<&str>,
) -> String {
    let digest_json = serde_json::to_string_pretty(digest).unwrap_or_default();
    let mut prompt = String::new();
    let _ = writeln!(
        prompt,
        "## Deterministic Execution Digest\n```json\n{}\n```\n",
        truncate_utf8(&digest_json, 18_000)
    );
    let _ = writeln!(
        prompt,
        "## Current Active M02 Imprints\n```json\n{}\n```\n",
        truncate_utf8(current_rules_json, 10_000)
    );
    if let Some(rej) = prior_rejections {
        let _ = writeln!(
            prompt,
            "## Deterministic Gate Rejections From Prior Draft (Fix These Exactly)\n{rej}\n\
             Return a corrected JSON object keeping valid proposals and fixing or dropping rejected ones."
        );
    }
    prompt
}

async fn invoke_reflector_llm(
    provider: &Arc<dyn LlmProvider>,
    model: &str,
    user_prompt: String,
) -> Result<ReflectionProposalBundle> {
    let req = LlmRequest {
        model: model.to_owned(),
        static_system_prefix: REFLECTOR_SYSTEM_PROMPT.to_owned(),
        messages: vec![ChatMessage::user(user_prompt)],
        tools: Vec::new(),
        visible_tool_mask: None,
        reasoning_effort: Some(ReasoningEffort::Low),
        cache_hint: None,
        temperature: Some(0.2),
        max_tokens: Some(16_384),
        timeout_ms: Some(180_000),
    };
    let resp = provider
        .complete(req)
        .await
        .map_err(|e| anyhow::anyhow!("reflector LLM request failed: {e}"))?;
    let json_text = extract_json_object(&resp.content)?;
    let bundle: ReflectionProposalBundle = serde_json::from_str(&json_text).with_context(|| {
        format!(
            "failed to deserialize ReflectionProposalBundle JSON: {}",
            truncate_utf8(&json_text, 300)
        )
    })?;
    Ok(bundle)
}

/// Runs the complete async reflection pipeline:
/// 1. Deterministic `imprint_sim` + `CorpusDigest` (0 LLM tokens).
/// 2. LLM structured proposal generation (with up to `max_self_correction_retries` gate retries).
/// 3. Atomic report & unified-diff emission into `<out_dir>/<stamp>/`.
pub async fn run_async_reflection(
    cfg: &ReflectRunConfig,
    episodes: &[CorpusEpisodeSpec],
    provider: Option<Arc<dyn LlmProvider>>,
) -> Result<ReflectRunArtifact> {
    let baseline_sim = simulate_corpus(
        episodes,
        &cfg.skill_roots,
        &cfg.overlay_roots,
        &cfg.skill_filter,
    )?;
    let digest = build_corpus_digest(&cfg.corpus_path, episodes, baseline_sim.clone())?;

    let current_rules = load_compiled_imprints_with_overlays(
        &cfg.skill_roots,
        &cfg.overlay_roots,
        &cfg.skill_filter,
    );
    let current_specs: Vec<serde_json::Value> = current_rules
        .iter()
        .map(|r| {
            serde_json::json!({
                "skill": r.skill_name,
                "spec": r.spec,
            })
        })
        .collect();
    let current_rules_json = serde_json::to_string_pretty(&current_specs)?;

    let outcome = if let Some(llm) = provider {
        let first_prompt = build_reflector_user_prompt(&digest, &current_rules_json, None);
        let first_bundle = invoke_reflector_llm(&llm, &cfg.model, first_prompt).await?;
        let mut validated = validate_proposal_bundle(
            &first_bundle,
            episodes,
            &cfg.skill_roots,
            &cfg.overlay_roots,
            &cfg.skill_filter,
            &baseline_sim,
        )?;
        let mut retries = 0usize;
        while !validated.rejected.is_empty() && retries < cfg.max_self_correction_retries {
            retries += 1;
            let mut diag = String::new();
            for r in &validated.rejected {
                let _ = writeln!(diag, "- `{}` rejected: {}", r.proposal_id, r.reason);
            }
            let retry_prompt =
                build_reflector_user_prompt(&digest, &current_rules_json, Some(&diag));
            if let Ok(revised) = invoke_reflector_llm(&llm, &cfg.model, retry_prompt).await
                && let Ok(revalidated) = validate_proposal_bundle(
                    &revised,
                    episodes,
                    &cfg.skill_roots,
                    &cfg.overlay_roots,
                    &cfg.skill_filter,
                    &baseline_sim,
                )
            {
                validated = revalidated;
            } else {
                break;
            }
        }
        validated
    } else {
        // Offline digest-only mode (0 LLM calls).
        ValidatedReflectionOutcome {
            accepted: ReflectionProposalBundle {
                summary: "Deterministic digest-only reflection (no LLM invoked).".to_owned(),
                ..ReflectionProposalBundle::default()
            },
            rejected: Vec::new(),
            sim_comparison: None,
        }
    };

    let stamp = format_compact_stamp_utc(now_epoch_ms());
    let report_dir = cfg.out_dir.join(format!("reflect-{stamp}"));
    let patches_dir = report_dir.join("patches");
    std::fs::create_dir_all(&patches_dir)
        .with_context(|| format!("failed to create report dir {}", report_dir.display()))?;

    // Emit unified diffs for every accepted overlay imprint/skill/resource.
    for prop in outcome
        .accepted
        .trigger_patches
        .iter()
        .chain(outcome.accepted.new_imprints.iter())
    {
        let new_yaml = render_imprint_overlay_yaml(&prop.imprint)?;
        let old_yaml = current_rules
            .iter()
            .find(|r| r.spec.id == prop.imprint.id)
            .and_then(|r| render_imprint_overlay_yaml(&r.spec).ok())
            .unwrap_or_default();
        let target_label = format!("overlay/{}/imprints/{}.yaml", prop.target_skill, prop.imprint.id);
        let diff = unified_diff(&old_yaml, &new_yaml, &target_label, 3);
        let _ = std::fs::write(patches_dir.join(format!("{}.diff", prop.proposal_id)), diff);
    }
    for prop in &outcome.accepted.skill_patches {
        let target_label = format!("overlay/{}/SKILL.md", prop.skill_name);
        let diff = unified_diff("", &prop.markdown, &target_label, 3);
        let _ = std::fs::write(patches_dir.join(format!("{}.diff", prop.proposal_id)), diff);
    }
    for prop in &outcome.accepted.resource_gaps {
        let target_label = format!("overlay/{}/references/{}.md", prop.target_skill, prop.reference_slug);
        let diff = unified_diff("", &prop.markdown, &target_label, 3);
        let _ = std::fs::write(patches_dir.join(format!("{}.diff", prop.proposal_id)), diff);
    }

    let kb_gaps_path = report_dir.join("kb_gaps.md");
    let reusable_assets_path = report_dir.join("reusable_assets.md");
    let tuning_recommendations_path = report_dir.join("tuning_recommendations.md");
    let proposals_json_path = report_dir.join("proposals.json");
    let report_md_path = report_dir.join("report.md");

    std::fs::write(&kb_gaps_path, render_kb_gaps_md(&digest))?;
    std::fs::write(&reusable_assets_path, render_reusable_assets_md(&digest))?;
    std::fs::write(
        &tuning_recommendations_path,
        render_tuning_recommendations_md(&digest),
    )?;
    std::fs::write(
        &proposals_json_path,
        serde_json::to_string_pretty(&outcome)?,
    )?;
    std::fs::write(
        &report_md_path,
        render_reflection_report_md(&digest, &outcome, &report_dir),
    )?;

    let accepted_count = outcome.accepted.trigger_patches.len()
        + outcome.accepted.new_imprints.len()
        + outcome.accepted.skill_patches.len()
        + outcome.accepted.resource_gaps.len();
    let rejected_count = outcome.rejected.len();

    Ok(ReflectRunArtifact {
        report_dir,
        report_md_path,
        proposals_json_path,
        kb_gaps_path,
        reusable_assets_path,
        tuning_recommendations_path,
        accepted_count,
        rejected_count,
        outcome,
    })
}

fn render_reflection_report_md(
    digest: &CorpusDigest,
    outcome: &ValidatedReflectionOutcome,
    report_dir: &Path,
) -> String {
    let mut md = String::from("# Async Reflection & Skill Evolution Report\n\n");
    let _ = writeln!(md, "- Corpus: `{}` ({} episodes)", digest.corpus_root, digest.episode_count);
    let _ = writeln!(md, "- Report directory: `{}`", report_dir.display());
    if !outcome.accepted.summary.is_empty() {
        let _ = writeln!(md, "\n## Summary\n\n{}", outcome.accepted.summary);
    }
    if let Some(cmp) = &outcome.sim_comparison {
        let _ = writeln!(md, "\n## Deterministic M02 Imprint Replay Gate (`imprint_sim`)\n");
        let _ = writeln!(md, "- Verdict: **`{:?}`**", cmp.verdict);
        let _ = writeln!(
            md,
            "- Expected hits: `{}` -> `{}` | Forbidden FP: `{}` -> `{}`",
            cmp.baseline_expected_hits,
            cmp.candidate_expected_hits,
            cmp.baseline_forbidden_hits,
            cmp.candidate_forbidden_hits
        );
        for d in &cmp.diagnostics {
            let _ = writeln!(md, "- {d}");
        }
    }
    let _ = writeln!(md, "\n## Accepted Proposals (Isolated Overlay Only)\n");
    let _ = writeln!(
        md,
        "- Trigger patches: `{}` | New imprints: `{}` | Skill patches: `{}` | Resource references: `{}`",
        outcome.accepted.trigger_patches.len(),
        outcome.accepted.new_imprints.len(),
        outcome.accepted.skill_patches.len(),
        outcome.accepted.resource_gaps.len()
    );
    for p in outcome
        .accepted
        .trigger_patches
        .iter()
        .chain(outcome.accepted.new_imprints.iter())
    {
        let _ = writeln!(
            md,
            "- [Imprint] `{}` -> `{}/imprints/{}.yaml`: {}",
            p.proposal_id, p.target_skill, p.imprint.id, p.rationale
        );
    }
    for p in &outcome.accepted.skill_patches {
        let _ = writeln!(
            md,
            "- [Skill] `{}` -> `{}/SKILL.md`: {}",
            p.proposal_id, p.skill_name, p.rationale
        );
    }
    for p in &outcome.accepted.resource_gaps {
        let _ = writeln!(
            md,
            "- [Resource] `{}` -> `{}/references/{}.md`: {}",
            p.proposal_id, p.target_skill, p.reference_slug, p.rationale
        );
    }
    if !outcome.rejected.is_empty() {
        let _ = writeln!(md, "\n## Rejected Proposals (Blocked by Safety/Sim Gate)\n");
        for r in &outcome.rejected {
            let _ = writeln!(md, "- `{}`: {}", r.proposal_id, r.reason);
        }
    }
    if !outcome.accepted.tuning_suggestions.is_empty() {
        let _ = writeln!(md, "\n## Profile Tuning Suggestions\n");
        for s in &outcome.accepted.tuning_suggestions {
            let _ = writeln!(md, "- {s}");
        }
    }
    md
}
