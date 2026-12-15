//! Headless CLI handler for `qioqio-harness reflect {sim|run|apply}`.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use qioqio_core::LlmProvider;
use qioqio_profiles::loader::QioqioHome;
use serde_json::json;

use crate::commands::{ReflectApplyArgs, ReflectArgs, ReflectCommand, ReflectRunArgs, ReflectSimArgs};
use crate::mock_script::ScriptedMockLlm;
use crate::reflect::actor::{ReflectRunConfig, run_async_reflection};
use crate::reflect::apply::apply_reflection_proposals;
use crate::reflect::imprint_sim::{compare_sim_reports, load_corpus_episodes, simulate_corpus};
use crate::reflect::proposals::parse_proposal_kinds;

use super::llm::build_llm_for_role;
use super::llm_chain::{build_env_llm_pool, resolve_reflect_env_llm_chain};
use super::profile::{
    load_effective_profile, resolve_builtin_skills_dir, resolve_profiles_dir,
    resolve_skill_overlay_dirs,
};

pub async fn exec_reflect(args: ReflectArgs) -> Result<()> {
    match args.command {
        ReflectCommand::Sim(sim) => exec_reflect_sim(sim),
        ReflectCommand::Run(run) => exec_reflect_run(run).await,
        ReflectCommand::Apply(apply) => exec_reflect_apply(apply),
    }
}

fn resolve_skill_roots(explicit: &[PathBuf]) -> Vec<PathBuf> {
    if !explicit.is_empty() {
        return explicit.to_vec();
    }
    resolve_builtin_skills_dir().into_iter().collect()
}

fn resolve_overlay_roots(explicit: &[PathBuf]) -> Vec<PathBuf> {
    if !explicit.is_empty() {
        return explicit.to_vec();
    }
    resolve_skill_overlay_dirs()
}

fn exec_reflect_sim(args: ReflectSimArgs) -> Result<()> {
    let episodes = load_corpus_episodes(&args.corpus)?;
    let skill_roots = resolve_skill_roots(&args.skills_dir);
    let base_overlays = resolve_overlay_roots(&args.overlay_dir);

    let baseline = simulate_corpus(&episodes, &skill_roots, &base_overlays, &args.skills)?;
    let candidate = if !args.candidate_overlay_dir.is_empty() {
        let mut cand_overlays = args.candidate_overlay_dir.clone();
        cand_overlays.extend(base_overlays.iter().cloned());
        Some(simulate_corpus(
            &episodes,
            &skill_roots,
            &cand_overlays,
            &args.skills,
        )?)
    } else {
        None
    };
    let comparison = candidate
        .as_ref()
        .map(|cand| compare_sim_reports(&baseline, cand));

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "baseline": baseline,
                "candidate": candidate,
                "comparison": comparison,
            }))?
        );
        return Ok(());
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "M02 Imprint Replay Simulation ({} episodes, {} rules)",
        baseline.episode_count, baseline.rule_count
    );
    let _ = writeln!(
        out,
        "{:<34} | {:<16} | {:>5} | {:>8} | {:>8} | {:>8} | {:>6}",
        "IMPRINT_ID", "SKILL", "FIRES", "EPISODES", "EXP_HIT", "FORB_FP", "MED_ST"
    );
    for m in &baseline.per_imprint {
        let med = m
            .median_first_fire_step
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".to_owned());
        let _ = writeln!(
            out,
            "{:<34} | {:<16} | {:>5} | {:>3}/{:<4} | {:>3}/{:<4} | {:>3}/{:<4} | {:>6}",
            m.imprint_id,
            m.skill_name,
            m.total_fires,
            m.episodes_fired,
            m.total_episodes,
            m.expected_hits,
            m.expected_episodes,
            m.forbidden_hits,
            m.forbidden_episodes,
            med
        );
    }
    if let Some(cmp) = comparison {
        let _ = writeln!(out, "\nCandidate Overlay Gate Verdict: {:?}", cmp.verdict);
        for d in cmp.diagnostics {
            let _ = writeln!(out, "  - {d}");
        }
    }
    print!("{out}");
    Ok(())
}

async fn exec_reflect_run(args: ReflectRunArgs) -> Result<()> {
    let episodes = load_corpus_episodes(&args.corpus)?;
    let skill_roots = resolve_skill_roots(&args.skills_dir);
    let overlay_roots = resolve_overlay_roots(&args.overlay_dir);
    let out_dir = args
        .out_dir
        .unwrap_or_else(|| QioqioHome::resolve(None).join("reflection_reports"));

    let (provider, model): (Option<Arc<dyn LlmProvider>>, String) = if args.digest_only {
        (None, "digest-only".to_owned())
    } else if let Some(ref mock_path) = args.mock_script {
        let mock = ScriptedMockLlm::from_file(mock_path)?;
        let profile = qioqio_profiles::ProfileConfig::default();
        let llm = build_llm_for_role(&profile, "reflector", Some(&mock))?;
        (Some(llm), "mock-reflector".to_owned())
    } else {
        let profiles_dir = resolve_profiles_dir(args.profiles_dir.as_deref());
        let profile =
            load_effective_profile(&profiles_dir, args.model_profile.as_deref(), None, &[], None)
                .unwrap_or_default();
        if let Some(chain_spec) = resolve_reflect_env_llm_chain() {
            let model_name = args
                .model
                .clone()
                .unwrap_or_else(|| chain_spec.primary().model.clone());
            let (llm, _guard) = build_env_llm_pool(&profile, &chain_spec, None)?;
            (Some(llm), model_name)
        } else {
            let model_name = args
                .model
                .clone()
                .unwrap_or_else(|| profile.model.default_model.clone());
            let llm = build_llm_for_role(&profile, "reflector", None)?;
            (Some(llm), model_name)
        }
    };

    let mut focus_instructions = args.focus;
    if let Some(ref focus_path) = args.focus_file {
        let content = std::fs::read_to_string(focus_path).with_context(|| {
            format!(
                "failed to read --focus-file '{}'",
                focus_path.display()
            )
        })?;
        if !content.trim().is_empty() {
            focus_instructions.push(content);
        }
    }
    let allowed_kinds = parse_proposal_kinds(&args.kinds)?;

    let cfg = ReflectRunConfig {
        corpus_path: args.corpus,
        skill_roots,
        overlay_roots,
        skill_filter: args.skills,
        out_dir,
        model,
        max_self_correction_retries: args.max_retries,
        focus_instructions,
        allowed_kinds,
        sanitize_gate_enabled: !args.no_sanitize_gate,
    };

    let artifact = run_async_reflection(&cfg, &episodes, provider).await?;

    // Optional staging straight into isolated overlay when `--stage-overlay` is requested.
    let mut staged_outcome = None;
    if let Some(ref stage_dir) = args.stage_overlay {
        let builtin_roots: Vec<PathBuf> = resolve_builtin_skills_dir().into_iter().collect();
        staged_outcome = Some(apply_reflection_proposals(
            &artifact.proposals_json_path,
            stage_dir,
            &builtin_roots,
            &[],
        )?);
    }

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "artifact": artifact,
                "staged_overlay": staged_outcome,
            }))?
        );
    } else {
        println!(
            "Reflection report written to: {}\nAccepted proposals: {} | Rejected by gate: {}",
            artifact.report_dir.display(),
            artifact.accepted_count,
            artifact.rejected_count
        );
        if let Some(st) = staged_outcome {
            println!(
                "Staged {} files into isolated overlay: {}",
                st.written_files.len(),
                st.overlay_dir.display()
            );
        }
    }
    Ok(())
}

fn exec_reflect_apply(args: ReflectApplyArgs) -> Result<()> {
    let proposals_path = if args.report.is_dir() {
        args.report.join("proposals.json")
    } else {
        args.report.clone()
    };
    if !proposals_path.is_file() {
        bail!(
            "proposals.json not found at '{}'",
            proposals_path.display()
        );
    }
    let overlay_dir = args.overlay_dir.unwrap_or_else(|| {
        resolve_skill_overlay_dirs()
            .into_iter()
            .next()
            .unwrap_or_else(|| QioqioHome::resolve(None).join("skill_overlays"))
    });
    let builtin_roots: Vec<PathBuf> = resolve_builtin_skills_dir().into_iter().collect();
    let res = apply_reflection_proposals(&proposals_path, &overlay_dir, &builtin_roots, &args.only)?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!(
            "Applied {} overlay file(s) into isolated layer '{}'",
            res.written_files.len(),
            res.overlay_dir.display()
        );
        for f in &res.written_files {
            println!("  + {}", f.display());
        }
        if let Some(arch) = &res.archive_dir {
            println!("Backed up previous overlay files to: {}", arch.display());
        }
    }
    Ok(())
}
