//! Skill-variant orchestration for the Solidity audit benchmark.
//!
//! `eval --suite <manifest with "skill_ablation">` becomes a three-stage driver that needs
//! no CLI change:
//!
//! 1. **Parent** — for every declared variant it stages a skills root (a private copy of the
//!    chosen skill directories minus any `without` component, or an empty directory for the
//!    bare variant) and re-invokes its own
//!    binary (`eval --suite … --out …/report.json`) with `QIOQIO_SKILLS_DIR` and
//!    `QIOQIO_EVAL_SKILL_VARIANT` set. Each child is a pristine process: no plugin, blackboard
//!    or session state can leak between variants. With `QIOQIO_EVAL_PARALLELISM > 1` the unit
//!    of work becomes one (variant, task) shard and up to that many children run at once,
//!    launched `QIOQIO_EVAL_LAUNCH_STAGGER_SECS` apart so the model provider's rate limit is
//!    not hit by a simultaneous start.
//! 2. **Child** — runs its variant (optionally filtered by `QIOQIO_EVAL_TASKS`), seeding every
//!    trial from the built benchmark range and verifying Detect/Patch afterwards.
//! 3. **Merge** — variant reports are combined and ranked by the GEPA comparator. Setting
//!    `QIOQIO_EVAL_MERGE_DIR` skips stage 1 and merges reports that already exist, and
//!    `QIOQIO_EVAL_RESUME=1` skips shards whose report is already on disk.
//!
//! `QIOQIO_EVAL_VARIANTS=a,b` restricts the run to those variants (e.g. only the two
//! baselines during diagnosis, before a candidate exists).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::EvalRunner;
use crate::ablation::{SkillAblationReport, stage_skills};
use crate::error::{EvalError, EvalResult};
use crate::report::EvalSuiteReport;
use crate::runner::EvalRunOptions;
use crate::suite::{
    ENV_MERGE_DIR, ENV_SKILL_VARIANT, ENV_SKILLS_DIR, ENV_TASK_FILTER, EvalSuiteManifest,
    EvalTaskManifest, SkillAblationSpec, SkillVariant, task_filter,
};
use crate::workspace::TempWorkspace;

/// Maximum number of (variant, task) shards running at once.
pub const ENV_PARALLELISM: &str = "QIOQIO_EVAL_PARALLELISM";
/// Comma separated variant ids to run; unset runs every declared variant.
pub const ENV_VARIANTS: &str = "QIOQIO_EVAL_VARIANTS";
/// Seconds between child launches in parallel mode.
pub const ENV_LAUNCH_STAGGER: &str = "QIOQIO_EVAL_LAUNCH_STAGGER_SECS";
/// `1` = skip shards whose report file already exists (resume after an interruption).
pub const ENV_RESUME: &str = "QIOQIO_EVAL_RESUME";
/// `1` (merge-only mode) = re-judge every archived trial with the current verifier before
/// merging, instead of trusting the stored verdicts.
pub const ENV_RESCORE: &str = "QIOQIO_EVAL_RESCORE";

const REPORT_FILE: &str = "report.json";
const SHARDS_DIR: &str = "shards";
const CHILD_ERROR_TAIL: usize = 2000;
const DEFAULT_LAUNCH_STAGGER_SECS: u64 = 30;
/// Many model providers reject a burst of simultaneous first requests.
pub const DEFAULT_PARALLELISM: usize = 1;

/// One child process to spawn.
struct ChildSpec {
    label: String,
    stage: PathBuf,
    variant: String,
    /// Single task id for a shard, `None` for a whole-variant child.
    task: Option<String>,
    report_path: PathBuf,
}

/// `QIOQIO_EVAL_VARIANTS` as a set; `None` when unset or empty.
pub fn variant_filter(raw: Option<&str>) -> Option<BTreeSet<String>> {
    let set: BTreeSet<String> = parse_list(raw?);
    (!set.is_empty()).then_some(set)
}

fn parse_list(raw: &str) -> BTreeSet<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parallelism from the environment, falling back to 1 and never below 1.
pub fn parse_parallelism(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_PARALLELISM)
        .max(1)
}

fn launch_stagger() -> Duration {
    let secs = std::env::var(ENV_LAUNCH_STAGGER)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_LAUNCH_STAGGER_SECS);
    Duration::from_secs(secs)
}

fn resume_enabled() -> bool {
    std::env::var(ENV_RESUME)
        .is_ok_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
}

/// Where the report of a (variant, task) shard is written.
pub fn shard_report_path(artifact_dir: &Path, variant: &str, task: &str) -> PathBuf {
    artifact_dir
        .join(SHARDS_DIR)
        .join(variant)
        .join(task)
        .join(REPORT_FILE)
}

fn child_command(
    exe: &Path,
    suite_path: &Path,
    opts: EvalRunOptions,
    child: &ChildSpec,
) -> EvalResult<tokio::process::Command> {
    if let Some(parent) = child.report_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut cmd = tokio::process::Command::new(exe);
    cmd.arg("eval")
        .arg("--suite")
        .arg(suite_path)
        .arg("--out")
        .arg(&child.report_path)
        .args(["--format", "json"])
        .args(opts.disable_scaffolds.then_some("--disable-scaffolds"))
        .args(opts.compare_deletion.then_some("--compare-deletion"))
        .env(ENV_SKILLS_DIR, &child.stage)
        .env(ENV_SKILL_VARIANT, &child.variant)
        .env_remove(ENV_MERGE_DIR)
        .env_remove(ENV_VARIANTS)
        .env_remove(ENV_PARALLELISM)
        .env_remove(ENV_RESUME)
        .env_remove(ENV_RESCORE)
        .stdin(std::process::Stdio::null());
    if let Some(task) = &child.task {
        // Shard child: exactly this task.
        cmd.env(ENV_TASK_FILTER, task);
    }
    // A whole-variant child applies `QIOQIO_EVAL_TASKS` itself, so the variable is inherited.
    Ok(cmd)
}

async fn run_child(mut cmd: tokio::process::Command, label: String) -> Result<(), String> {
    let output = cmd
        .output()
        .await
        .map_err(|err| format!("{label}: cannot spawn: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail: String = stderr
        .chars()
        .rev()
        .take(CHILD_ERROR_TAIL)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Err(format!("{label}: exited with {}: {tail}", output.status))
}

/// Child mode: runs one variant (optionally filtered by [`ENV_TASK_FILTER`]).
pub async fn run_variant(
    runner: &EvalRunner,
    suite: &EvalSuiteManifest,
    opts: EvalRunOptions,
    spec: &SkillAblationSpec,
    variant: &SkillVariant,
) -> EvalResult<EvalSuiteReport> {
    let mut filtered = suite.clone();
    if let Some(ids) = task_filter() {
        filtered.tasks.retain(|task| ids.contains(&task.id));
    }
    filtered.skill_ablation = None;
    let context = crate::runner::TrialContext {
        variant: Some(variant.id.clone()),
        artifact_dir: Some(spec.artifact_dir(&suite.suite_name)),
        bench_dir: Some(spec.bench_dir()),
    };
    let mut report = runner
        .run_single_pass(&filtered, opts.disable_scaffolds, &context)
        .await?;
    report.variant = Some(variant.id.clone());
    report.suite_name = suite.suite_name.clone();
    report.refresh_audit_summary();
    Ok(report)
}

fn read_report(path: &Path) -> Option<EvalSuiteReport> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn collect_reports(dir: &Path, suite_name: &str, out: &mut Vec<EvalSuiteReport>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_reports(&path, suite_name, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some(REPORT_FILE)
            && let Some(report) = read_report(&path)
            && report.suite_name == suite_name
            && report.variant.is_some()
        {
            out.push(report);
        }
    }
}

/// Tasks selected through [`ENV_TASK_FILTER`] (all when unset), in declaration order. The
/// parent honours it when it builds the (variant, task) shards, so a filtered smoke run does
/// not spawn children for the tasks it was told to skip.
fn shard_tasks<'a>(
    suite: &'a EvalSuiteManifest,
    filter: Option<&BTreeSet<String>>,
) -> Vec<&'a EvalTaskManifest> {
    suite
        .tasks
        .iter()
        .filter(|task| filter.is_none_or(|ids| ids.contains(&task.id)))
        .collect()
}

/// Variants selected through [`ENV_VARIANTS`], in declaration order.
fn selected_variants(spec: &SkillAblationSpec) -> Vec<SkillVariant> {
    let filter = variant_filter(std::env::var(ENV_VARIANTS).ok().as_deref());
    spec.variants
        .iter()
        .filter(|v| filter.as_ref().is_none_or(|set| set.contains(&v.id)))
        .cloned()
        .collect()
}

/// Spawns every child. Failures do not abort the run: the merge step reports the shards
/// that are missing so a single crashed child cannot hide the others.
async fn spawn_children(
    suite: &EvalSuiteManifest,
    spec: &SkillAblationSpec,
    opts: EvalRunOptions,
    artifact_dir: &Path,
    suite_path: &Path,
) -> EvalResult<Vec<String>> {
    let staging = TempWorkspace::new("skills")?;
    let mut stages: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut children = Vec::new();
    let parallelism = parse_parallelism(std::env::var(ENV_PARALLELISM).ok().as_deref());
    let resume = resume_enabled();
    let tasks = shard_tasks(suite, task_filter().as_ref());
    for variant in selected_variants(spec) {
        let stage = stage_skills(staging.path(), &variant, &variant.without)?;
        if parallelism == 1 {
            let report_path = artifact_dir.join(&variant.id).join(REPORT_FILE);
            if resume && report_path.is_file() {
                continue;
            }
            children.push(ChildSpec {
                label: format!("variant {}", variant.id),
                report_path,
                stage,
                variant: variant.id.clone(),
                task: None,
            });
            continue;
        }
        stages.insert(variant.id.clone(), stage);
        for task in &tasks {
            let report_path = shard_report_path(artifact_dir, &variant.id, &task.id);
            if resume && report_path.is_file() {
                continue;
            }
            children.push(ChildSpec {
                label: format!("shard {}/{}", variant.id, task.id),
                report_path,
                stage: stages[&variant.id].clone(),
                variant: variant.id.clone(),
                task: Some(task.id.clone()),
            });
        }
    }

    let exe = std::env::current_exe().map_err(EvalError::Io)?;
    let stagger = launch_stagger();
    let mut failures = Vec::new();
    let mut queue = children.into_iter();
    let mut running: tokio::task::JoinSet<Result<(), String>> = tokio::task::JoinSet::new();
    loop {
        while running.len() < parallelism
            && let Some(child) = queue.next()
        {
            let label = child.label.clone();
            let cmd = child_command(&exe, suite_path, opts, &child)?;
            running.spawn(async move { run_child(cmd, label).await });
            if stagger.is_zero() {
                continue;
            }
            tokio::time::sleep(stagger).await;
        }
        let Some(joined) = running.join_next().await else {
            break;
        };
        match joined {
            Ok(Err(failure)) => failures.push(failure),
            Err(join) => failures.push(format!("child task panicked: {join}")),
            Ok(Ok(())) => {}
        }
    }
    Ok(failures)
}

/// Parent mode: spawns the children, then merges. With [`ENV_MERGE_DIR`] set it only merges
/// the reports already present under that directory.
pub async fn run_skill_ablation(
    suite: &EvalSuiteManifest,
    opts: EvalRunOptions,
    spec: &SkillAblationSpec,
) -> EvalResult<EvalSuiteReport> {
    let artifact_dir = spec.artifact_dir(&suite.suite_name);
    let suite_path = suite.source.as_deref().ok_or_else(|| {
        EvalError::Execution("skill ablation needs a suite loaded from a file".to_owned())
    })?;
    let merge_dir = std::env::var_os(ENV_MERGE_DIR).map(PathBuf::from);
    if merge_dir.is_none() {
        for failure in spawn_children(suite, spec, opts, &artifact_dir, suite_path).await? {
            eprintln!("[skill-ablation] {failure}");
        }
    }

    if let Some(dir) = &merge_dir
        && std::env::var(ENV_RESCORE).is_ok_and(|v| v.trim() == "1")
    {
        let rescored = crate::rescore::rescore_artifacts(dir, suite, spec).await?;
        eprintln!(
            "[skill-ablation] re-judged {} archived trial(s), {} verdict file(s) changed",
            rescored.trials, rescored.changed
        );
    }

    let mut reports = Vec::new();
    match &merge_dir {
        Some(dir) => collect_reports(dir, &suite.suite_name, &mut reports),
        None => collect_reports(&artifact_dir, &suite.suite_name, &mut reports),
    }
    if reports.is_empty() {
        let searched = merge_dir
            .as_deref()
            .unwrap_or(&artifact_dir)
            .display()
            .to_string();
        return Err(EvalError::Execution(format!(
            "no variant reports found under '{searched}' (expected `<variant>/report.json`); run the suite first"
        )));
    }
    let task_ids: Vec<String> = suite.tasks.iter().map(|t| t.id.clone()).collect();
    let ablation = SkillAblationReport::build(spec, &reports, &task_ids);
    let winner = ablation.gepa.winner.clone();
    let representative = ablation
        .variants
        .iter()
        .find(|v| Some(&v.id) == winner.as_ref())
        .or_else(|| ablation.variants.last());
    let Some(representative) = representative else {
        return Err(EvalError::Execution(
            "no variant produced a report".to_owned(),
        ));
    };
    let rep_tasks: Vec<_> = reports
        .iter()
        .filter(|r| r.variant.as_deref() == Some(representative.id.as_str()))
        .flat_map(|r| r.tasks.iter().cloned())
        .collect();
    if rep_tasks.is_empty() {
        return Err(EvalError::Execution(format!(
            "no report found for variant '{}'",
            representative.id
        )));
    }
    let mut merged = EvalSuiteReport::from_tasks(
        suite.suite_name.clone(),
        opts.disable_scaffolds,
        rep_tasks,
    );
    merged.audit = Some(representative.summary.clone());
    merged.skill_ablation = Some(ablation);
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_parsers_are_lenient() {
        assert_eq!(parse_parallelism(Some("3")), 3);
        assert_eq!(parse_parallelism(Some("0")), 1);
        assert_eq!(parse_parallelism(Some("garbage")), DEFAULT_PARALLELISM);
        assert_eq!(parse_parallelism(None), 1);
        assert_eq!(variant_filter(None), None);
        assert_eq!(variant_filter(Some(" , ")), None);
        assert_eq!(
            variant_filter(Some("bare, v0.6_baseline"))
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            vec!["bare".to_owned(), "v0.6_baseline".to_owned()]
        );
    }

    #[test]
    fn task_filter_selects_shards_before_children_are_spawned() {
        let suite: EvalSuiteManifest = serde_json::from_str(
            r#"{"schema_version":1,"suite_name":"s","tasks":[{"id":"a","profile":"p","prompt":"x"},{"id":"b","profile":"p","prompt":"x"}]}"#,
        )
        .unwrap();
        let ids = || {
            shard_tasks(&suite, None)
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(), vec!["a", "b"]);
        let only = BTreeSet::from(["b".to_owned()]);
        let selected = shard_tasks(&suite, Some(&only));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "b");
    }

    #[test]
    fn shard_reports_live_under_the_variant_and_task() {
        let path = shard_report_path(Path::new("/art"), "candidate", "p1_case");
        assert_eq!(
            path,
            PathBuf::from("/art/shards/candidate/p1_case/report.json")
        );
    }

    #[test]
    fn child_command_sets_staging_and_scope_env() {
        let dir = TempWorkspace::new("child-cmd").unwrap();
        let child = ChildSpec {
            label: "shard v/t".to_owned(),
            stage: dir.path().join("stage"),
            variant: "v".to_owned(),
            task: Some("t".to_owned()),
            report_path: dir.path().join("out/report.json"),
        };
        let cmd = child_command(
            Path::new("/bin/true"),
            Path::new("/suites/s.json"),
            EvalRunOptions::default(),
            &child,
        )
        .unwrap();
        let debug = format!("{cmd:?}");
        assert!(debug.contains("QIOQIO_SKILLS_DIR="), "{debug}");
        assert!(debug.contains("QIOQIO_EVAL_SKILL_VARIANT=\"v\""), "{debug}");
        assert!(debug.contains("QIOQIO_EVAL_TASKS=\"t\""), "{debug}");
        assert!(debug.contains("--out"), "{debug}");
        assert!(!debug.contains("--disable-scaffolds"), "{debug}");
        assert!(
            dir.path().join("out").is_dir(),
            "report directory is pre-created"
        );
    }

    #[test]
    fn variant_selection_follows_env_and_declaration_order() {
        let spec = SkillAblationSpec {
            variants: vec![
                serde_json::from_str(r#"{"id":"bare"}"#).unwrap(),
                serde_json::from_str(r#"{"id":"candidate","skills_dir":null}"#).unwrap(),
            ],
            bench_dir: None,
            artifact_dir: None,
        };
        // The environment is process-wide; only assert the order-preserving filter logic
        // through `variant_filter`, which `selected_variants` applies.
        let filter = variant_filter(Some("candidate,bare")).unwrap();
        let kept: Vec<String> = spec
            .variants
            .iter()
            .filter(|v| filter.contains(&v.id))
            .map(|v| v.id.clone())
            .collect();
        assert_eq!(kept, vec!["bare", "candidate"]);
    }
}
