//! Offline re-verification of archived trials.
//!
//! A trial costs an LLM trajectory; judging it does not. When a verifier changes, or a run
//! is interrupted, archived trials are re-judged from their artifacts without re-running the
//! agent: the work tree is rebuilt from the pristine case workspace plus the archived
//! `src_after/`, `test_poc/` and findings file, the Detect and Patch (forge) proofs are run
//! again, and both `trial.json` and the shard report's verdict are rewritten in place.
//!
//! Triggered in merge-only mode:
//!
//! ```text
//! QIOQIO_EVAL_MERGE_DIR=<artifact root> QIOQIO_EVAL_RESCORE=1 \
//!     qioqio-harness eval --suite <manifest> --out merged.json --format json
//! ```

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::audit::{AuditCase, FINDINGS_FILE};
use crate::error::{EvalError, EvalResult};
use crate::report::{AuditTrialSummary, EvalSuiteReport};
use crate::runner::judge_trial;
use crate::suite::{EvalSuiteManifest, SkillAblationSpec};
use crate::workspace::{TempWorkspace, copy_contents, sorted_entries};

const TRIAL_FILE: &str = "trial.json";
const EVENTS_FILE: &str = "events.jsonl";
const ALT_FINDINGS_FILES: [&str; 2] = ["audit_report.json", "findings.json"];

/// Outcome of a rescore pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rescored {
    /// Archived trials that were re-judged.
    pub trials: usize,
    /// Trials whose verdict file changed.
    pub changed: usize,
}

/// An archived trial directory: `<variant>/<task>__r<repeat>/`.
struct ArchivedTrial {
    variant: String,
    task_id: String,
    /// 1-based repeat number from the `__r<N>` suffix (reports store `N - 1`).
    repeat_number: usize,
    path: PathBuf,
}

fn parse_trial_dir(path: &Path) -> Option<ArchivedTrial> {
    let name = path.file_name()?.to_str()?;
    let (task_id, repeat) = name.rsplit_once("__r")?;
    let variant = path.parent()?.file_name()?.to_str()?.to_owned();
    Some(ArchivedTrial {
        variant,
        task_id: task_id.to_owned(),
        repeat_number: repeat.parse().ok()?,
        path: path.to_path_buf(),
    })
}

fn archived_trials(root: &Path) -> Vec<ArchivedTrial> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in sorted_entries(&dir).unwrap_or_default() {
            if !entry.is_dir() {
                continue;
            }
            if entry.join(TRIAL_FILE).is_file() && entry.join(EVENTS_FILE).is_file() {
                if let Some(trial) = parse_trial_dir(&entry) {
                    out.push(trial);
                }
            } else {
                stack.push(entry);
            }
        }
    }
    out.sort_by(|a, b| {
        (&a.variant, &a.task_id, a.repeat_number).cmp(&(&b.variant, &b.task_id, b.repeat_number))
    });
    out
}

/// Rebuilds the agent's final work tree from the archived pieces.
fn rebuild_work_tree(
    case_dir: &Path,
    case: &AuditCase,
    trial: &Path,
    work: &Path,
) -> EvalResult<()> {
    copy_contents(&case.workspace_dir(case_dir), work, Default::default(), &[])?;
    let src_after = trial.join("src_after");
    if src_after.is_dir() {
        if work.join("src").exists() {
            std::fs::remove_dir_all(work.join("src"))?;
        }
        copy_contents(&src_after, &work.join("src"), Default::default(), &[])?;
    }
    let poc = trial.join("test_poc");
    if poc.is_dir() {
        copy_contents(
            &poc,
            &work.join(crate::audit_patch::POC_DIR),
            Default::default(),
            &[],
        )?;
    }
    for name in std::iter::once(FINDINGS_FILE).chain(ALT_FINDINGS_FILES) {
        let source = trial.join(name);
        if source.is_file() {
            std::fs::copy(&source, work.join(name))?;
            break;
        }
    }
    Ok(())
}

fn read_summary(path: &Path) -> Option<AuditTrialSummary> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn find_reports(root: &Path, suite_name: &str) -> Vec<(PathBuf, EvalSuiteReport)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in sorted_entries(&dir).unwrap_or_default() {
            if entry.is_dir() {
                stack.push(entry);
            } else if entry.file_name().and_then(|n| n.to_str()) == Some("report.json")
                && let Ok(raw) = std::fs::read_to_string(&entry)
                && let Ok(report) = serde_json::from_str::<EvalSuiteReport>(&raw)
                && report.suite_name == suite_name
            {
                out.push((entry, report));
            }
        }
    }
    out
}

/// Rewrites the verdict of every archived trial under `artifact_root` with the current
/// verifier and patches the shard reports accordingly.
pub async fn rescore_artifacts(
    artifact_root: &Path,
    suite: &EvalSuiteManifest,
    spec: &SkillAblationSpec,
) -> EvalResult<Rescored> {
    let bench_dir = spec.bench_dir();
    let mut reports = find_reports(artifact_root, &suite.suite_name);
    let mut result = Rescored::default();
    for trial in archived_trials(artifact_root) {
        let Some(task) = suite
            .tasks
            .iter()
            .find(|t| t.id == trial.task_id && t.audit.is_some())
        else {
            continue;
        };
        let case_id = task
            .audit
            .as_ref()
            .map(|audit| audit.case.clone())
            .unwrap_or_default();
        let case_dir = bench_dir.join(case_id);
        let case = AuditCase::load(&case_dir)?;
        let tmp = TempWorkspace::new("rescore")?;
        let work = tmp.subdir("work")?;
        rebuild_work_tree(&case_dir, &case, &trial.path, &work)?;
        let (summary, _) = judge_trial(&case, &case_dir, &work, &trial.path).await?;
        result.trials += 1;

        let previous = read_summary(&trial.path.join(TRIAL_FILE));
        if previous.as_ref() != Some(&summary) {
            std::fs::write(
                trial.path.join(TRIAL_FILE),
                serde_json::to_string_pretty(&summary)?,
            )?;
            result.changed += 1;
        }
        for (path, report) in &mut reports {
            if report.variant.as_deref() != Some(trial.variant.as_str()) {
                continue;
            }
            let Some(index) = report.tasks.iter().position(|t| t.id == trial.task_id) else {
                continue;
            };
            let Some(trial_report) = report.tasks[index]
                .trials
                .iter_mut()
                .find(|t| t.repeat_index + 1 == trial.repeat_number)
            else {
                continue;
            };
            trial_report.audit = Some(summary.clone());
            trial_report.passed = summary.solve_passed;
            let old = &report.tasks[index];
            let mut rebuilt = crate::report::EvalTaskReport::from_trials(
                old.id.clone(),
                old.profile.clone(),
                old.model_profile.clone(),
                old.trials.clone(),
            );
            rebuilt.case = old.case.clone();
            report.tasks[index] = rebuilt;
            report.refresh_audit_summary();
            std::fs::write(path, serde_json::to_string_pretty(report)?)?;
        }
    }
    if result.trials == 0 {
        return Err(EvalError::Execution(format!(
            "no archived trials (`<variant>/<task>__r<N>/trial.json`) under '{}'",
            artifact_root.display()
        )));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{CaseLabel, DetectOutcome};
    use crate::report::{EvalTaskReport, EvalTrialReport};
    use crate::suite::{AuditCaseRef, EvalTaskManifest};
    use crate::trajectory::TrajectoryStats;

    fn write(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn hardened_case(root: &Path) {
        write(&root.join("n_case/workspace/src/c.sol"), "contract C {}");
        write(
            &root.join("n_case/oracle/case.json"),
            r#"{"case_id":"n_case","label":"hardened","mechanism":"access_control","title":"t","root_causes":[],"exploit_tests":[],"regression_tests":[],"hardening":[],"workspace_sha256":{}}"#,
        );
    }

    fn stale_summary() -> AuditTrialSummary {
        AuditTrialSummary {
            case_id: "n_case".to_owned(),
            label: CaseLabel::Hardened,
            mechanism: "access_control".to_owned(),
            solve_passed: true,
            detect: DetectOutcome {
                report_found: true,
                detect_passed: true,
                ..DetectOutcome::default()
            },
            patch: None,
            trajectory: TrajectoryStats::default(),
        }
    }

    #[tokio::test]
    async fn rejudges_archived_trials_and_patches_reports() {
        let root = TempWorkspace::new("rescore").unwrap();
        hardened_case(root.path());
        let art = root.subdir("art").unwrap();
        // An archived hardened trial whose stored verdict says "clean" but whose findings
        // file invents a high-severity issue.
        let trial = art.join("candidate/n_case__r1");
        write(
            &trial.join(EVENTS_FILE),
            r#"{"agent_id":"reviewer","payload":{"type":"model_response","content":"done","tool_calls":[],"usage":{"input_tokens":10,"output_tokens":2}}}"#,
        );
        write(
            &trial.join(FINDINGS_FILE),
            r#"{"findings":[{"severity":"high","contract":"C","function":"go"}]}"#,
        );
        write(
            &trial.join(TRIAL_FILE),
            &serde_json::to_string(&stale_summary()).unwrap(),
        );
        let task = EvalTaskManifest {
            id: "n_case".to_owned(),
            profile: "code-audit".to_owned(),
            model_profile: None,
            profile_overlay: None,
            prompt: "audit".to_owned(),
            mock_script: None,
            repeats: 1,
            audit: Some(AuditCaseRef {
                case: "n_case".to_owned(),
            }),
            expected: Default::default(),
        };
        let suite = EvalSuiteManifest {
            schema_version: 1,
            suite_name: "s".to_owned(),
            skill_ablation: Some(SkillAblationSpec {
                variants: vec![serde_json::from_str(r#"{"id":"candidate"}"#).unwrap()],
                bench_dir: Some(root.path().to_path_buf()),
                artifact_dir: None,
            }),
            source: None,
            tasks: vec![task.clone()],
        };
        let report_path = art.join("shards/candidate/n_case/report.json");
        let mut report = EvalSuiteReport::from_tasks(
            "s".to_owned(),
            false,
            vec![EvalTaskReport::from_trials(
                "n_case",
                "code-audit",
                None,
                vec![EvalTrialReport {
                    repeat_index: 0,
                    attempts: 1,
                    passed: true,
                    verified: false,
                    missing_files: vec![],
                    total_tokens: 12,
                    latency_ms: 5,
                    termination_kind: "completed".to_owned(),
                    error: None,
                    audit: Some(stale_summary()),
                }],
            )],
        );
        report.variant = Some("candidate".to_owned());
        write(
            &report_path,
            &serde_json::to_string_pretty(&report).unwrap(),
        );

        let spec = suite.skill_ablation.clone().unwrap();
        let result = rescore_artifacts(&art, &suite, &spec).await.unwrap();

        assert_eq!(
            result,
            Rescored {
                trials: 1,
                changed: 1
            }
        );
        let judged: AuditTrialSummary =
            serde_json::from_str(&std::fs::read_to_string(trial.join(TRIAL_FILE)).unwrap())
                .unwrap();
        assert!(
            !judged.solve_passed,
            "the invented high finding is a false positive"
        );
        assert_eq!(judged.detect.false_positives, 1);
        assert_eq!(judged.detect.report_source, FINDINGS_FILE);
        let updated: EvalSuiteReport =
            serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
        assert!(!updated.tasks[0].trials[0].passed);
        assert_eq!(
            updated.tasks[0].total_tokens, 12,
            "harness outcome fields survive"
        );
        assert_eq!(
            updated
                .audit
                .as_ref()
                .unwrap()
                .high_severity_false_positives,
            1
        );
    }

    #[test]
    fn trial_dir_names_are_parsed_and_sorted() {
        let root = TempWorkspace::new("rescore-names").unwrap();
        for name in ["bare/b__r2", "bare/a__r1", "candidate/a__r1", "junk"] {
            let dir = root.subdir(name).unwrap();
            write(&dir.join(TRIAL_FILE), "{}");
            write(&dir.join(EVENTS_FILE), "");
        }
        let found = archived_trials(root.path());
        let names: Vec<String> = found
            .iter()
            .map(|t| format!("{}/{}__r{}", t.variant, t.task_id, t.repeat_number))
            .collect();
        assert_eq!(
            names,
            vec!["bare/a__r1", "bare/b__r2", "candidate/a__r1"],
            "directories without the __r<N> suffix are not trials"
        );
        let _ = EvalTaskReport::from_trials("x", "p", None, vec![]);
    }
}
