//! Headless `qioqio-harness curate` entry point: the same rubric-driven,
//! reversible curator as the interactive `/curate`, driven from the CLI
//! without a controller or LLM round-trip.
//!
//! Flags:
//! - `--dry-run`: report only, zero writes (not even telemetry);
//! - `--force`: apply immediately, bypassing the cooldown gate;
//! - plain run: apply only when the gate is `Due` (dirty-bit short-circuit,
//!   dual threshold, `72h` cooldown, `5`-use probation all hold);
//! - `--json`: machine-readable summary instead of the markdown report.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use qioqio_profiles::loader::QioqioHome;
use qioqio_profiles::schema::CurateMode;
use serde_json::json;

use crate::commands::CurateArgs;
use crate::interactive::curate::{CuratorInput, apply_curator_plan, build_curator_plan};
use crate::interactive::skill_telemetry::{
    CurateGate, SkillStatsBook, evaluate_curate_gate, now_epoch_ms,
};
use crate::wiring::profile::{
    load_effective_profile, resolve_builtin_skills_dir, resolve_profiles_dir,
};

pub fn exec_curate(args: CurateArgs) -> Result<bool> {
    exec_curate_with_home(args, None)
}

/// `home_override` pins `$QIOQIO_HOME` for tests; production callers pass `None`.
pub fn exec_curate_with_home(args: CurateArgs, home_override: Option<PathBuf>) -> Result<bool> {
    if args.dry_run && args.force {
        bail!("--dry-run and --force are mutually exclusive");
    }
    let workdir: PathBuf = {
        let wd = args.workdir.unwrap_or_else(|| PathBuf::from("."));
        std::fs::canonicalize(&wd).unwrap_or(wd)
    };
    if !workdir.is_dir() {
        bail!("workdir '{}' is not a directory", workdir.display());
    }

    let qioqio_home = QioqioHome::resolve(home_override.as_deref());
    std::fs::create_dir_all(&qioqio_home)
        .with_context(|| format!("failed to create QIOQIO_HOME '{}'", qioqio_home.display()))?;
    let stats_path = SkillStatsBook::stats_path(&qioqio_home);
    let mut book = SkillStatsBook::load_or_default(&stats_path)?;
    let profiles_dir = resolve_profiles_dir(None);
    let profile =
        load_effective_profile(&profiles_dir, None, None, &[], None).unwrap_or_default();

    let now_ms = now_epoch_ms();
    if !args.force && !args.dry_run && profile.evolution.auto_curate_mode == CurateMode::Off {
        bail!("auto_curate_mode=off: pass --force to curate anyway");
    }

    let builtin_dir = resolve_builtin_skills_dir();
    let input = CuratorInput {
        workdir: &workdir,
        stats: &book,
        cfg: &profile.evolution,
        builtin_dir: builtin_dir.as_deref(),
        now_ms,
    };
    let plan = build_curator_plan(&input)?;
    if plan.keeps.is_empty() && plan.archives.is_empty() && plan.merges.is_empty() {
        let msg = "no skills to inspect: create or distill skills under .agents/skills/ first";
        if args.json {
            println!("{}", json!({"status": "noop", "reason": msg}));
        } else {
            println!("{msg}");
        }
        return Ok(true);
    }

    if args.dry_run {
        if args.json {
            println!(
                "{}",
                json!({
                    "status": "dry_run",
                    "would_archive": plan.archives.iter().map(|a| a.name.clone()).collect::<Vec<_>>(),
                    "would_merge": plan.merges.iter().map(|m| m.keeper.clone()).collect::<Vec<_>>(),
                })
            );
        } else {
            println!(
                "Dry-run: would merge {}, would archive {}\n\n{}",
                plan.merges.len(),
                plan.archives.len(),
                plan.report_md.trim_end()
            );
        }
        return Ok(true);
    }

    if !args.force {
        // Plain headless run honours the same gate as the interactive hint.
        match evaluate_curate_gate(&book, &profile.evolution, now_ms) {
            CurateGate::Due(_) => {}
            CurateGate::Clean(reason) => {
                if args.json {
                    println!("{}", json!({"status": "skipped", "reason": reason}));
                } else {
                    println!("curate skipped: {reason}");
                }
                return Ok(true);
            }
        }
    }

    let outcome = apply_curator_plan(&workdir, &plan, &mut book, now_ms)?;
    book.save_atomic(&stats_path)?;
    if args.json {
        println!(
            "{}",
            json!({
                "status": "ok",
                "archived": outcome.archived,
                "merged": outcome.merged,
                "skipped_changed": outcome.skipped_changed,
                "report": outcome.report_path.display().to_string(),
            })
        );
    } else {
        println!(
            "Curated: merged {}, archived {}; report: {}",
            outcome.merged.len(),
            outcome.archived.len(),
            outcome.report_path.display()
        );
        if !outcome.skipped_changed.is_empty() {
            println!("skipped (changed on disk): {}", outcome.skipped_changed.join(", "));
        }
    }
    Ok(true)
}
