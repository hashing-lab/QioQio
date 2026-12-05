use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;

use crate::audit::{AuditCase, CaseLabel, DetectInput};
use crate::audit_patch::{PatchOutcome, verify_patch};
use crate::error::{EvalError, EvalResult};
use crate::report::{
    AblationComparison, AuditTrialSummary, EvalSuiteReport, EvalTaskReport, EvalTrialReport,
};
use crate::suite::{AuditCaseRef, EvalSuiteManifest, EvalTaskManifest};
use crate::trajectory;
use crate::workspace::{CopyOptions, copy_contents, list_files};

static EVAL_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Markers of provider/transport failures (rate limit, timeout, a truncated response body)
/// as opposed to agent outcomes. The second one is the model adapter's generic wrapper for a
/// failed or malformed provider response; the harness does not tag it as transient.
const TRANSIENT_MARKERS: [&str; 2] = ["[transient:", "Error while generating a ChatResponse"];
/// Extra attempts granted when a trial dies from a transient infrastructure error.
pub const MAX_INFRA_RETRIES: usize = 2;
/// Cool-down before the first retry; grows linearly with the attempt number.
pub const INFRA_RETRY_BACKOFF: Duration = Duration::from_secs(90);

#[derive(Clone, Debug)]
pub struct EvalTrialRequest {
    pub task_id: String,
    pub repeat_index: usize,
    pub profile: String,
    pub model_profile: Option<String>,
    pub profile_overlay: Option<PathBuf>,
    pub prompt: String,
    pub mock_script: Option<PathBuf>,
    pub work_dir: PathBuf,
    pub session_dir: PathBuf,
    pub disable_scaffolds: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalTrialOutcome {
    pub verified: bool,
    pub total_tokens: u64,
    pub latency_ms: u64,
    pub termination_kind: String,
    pub error: Option<String>,
}

#[async_trait]
pub trait EvalTrialExecutor: Send + Sync {
    async fn run_trial(&self, req: EvalTrialRequest) -> EvalResult<EvalTrialOutcome>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvalRunOptions {
    pub disable_scaffolds: bool,
    pub compare_deletion: bool,
}

/// Per-run context threaded down to every trial by the skill-ablation driver.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TrialContext {
    /// Skill variant id, used to namespace artifacts.
    pub variant: Option<String>,
    /// When set, `events.jsonl`, the findings file and a summary are archived per trial.
    pub artifact_dir: Option<PathBuf>,
    /// Root of the built benchmark range, enabling Detect/Patch verification.
    pub bench_dir: Option<PathBuf>,
}

struct IsolatedTrialDir {
    root: PathBuf,
    work_dir: PathBuf,
    session_dir: PathBuf,
}

impl IsolatedTrialDir {
    fn create(task_id: &str, repeat_idx: usize, scaffolds_disabled: bool) -> EvalResult<Self> {
        let seq = EVAL_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let mode = if scaffolds_disabled { "noscaf" } else { "base" };
        let sanitized: String = task_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(32)
            .collect();
        let root = std::env::temp_dir().join(format!(
            "qioqio_eval_{sanitized}_{mode}_{repeat_idx}_{pid}_{seq}"
        ));
        let work_dir = root.join("work");
        let session_dir = root.join("session");
        std::fs::create_dir_all(&work_dir)?;
        std::fs::create_dir_all(&session_dir)?;
        Ok(Self {
            root,
            work_dir,
            session_dir,
        })
    }
}

impl Drop for IsolatedTrialDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A benchmark case bound to its built directory.
struct PreparedCase {
    dir: PathBuf,
    oracle: AuditCase,
}

impl PreparedCase {
    fn load(reference: &AuditCaseRef, bench_dir: &Path) -> EvalResult<Self> {
        let dir = bench_dir.join(&reference.case);
        Ok(Self {
            oracle: AuditCase::load(&dir)?,
            dir,
        })
    }

    fn workspace(&self) -> PathBuf {
        self.oracle.workspace_dir(&self.dir)
    }
}

pub struct EvalRunner {
    executor: Arc<dyn EvalTrialExecutor>,
    infra_backoff: Duration,
}

impl EvalRunner {
    pub fn new(executor: Arc<dyn EvalTrialExecutor>) -> Self {
        Self {
            executor,
            infra_backoff: INFRA_RETRY_BACKOFF,
        }
    }

    /// Overrides the cool-down between infrastructure retries (tests use a short one).
    pub fn with_infra_backoff(mut self, backoff: Duration) -> Self {
        self.infra_backoff = backoff;
        self
    }

    pub async fn run_suite(
        &self,
        suite: &EvalSuiteManifest,
        opts: EvalRunOptions,
    ) -> EvalResult<EvalSuiteReport> {
        if let Some(spec) = &suite.skill_ablation {
            if let Some(variant) = spec.selected_variant() {
                return crate::orchestrator::run_variant(self, suite, opts, spec, variant).await;
            }
            return crate::orchestrator::run_skill_ablation(suite, opts, spec).await;
        }
        if opts.compare_deletion {
            let baseline = self
                .run_single_pass(suite, false, &TrialContext::default())
                .await?;
            let without_scaffolds = self
                .run_single_pass(suite, true, &TrialContext::default())
                .await?;
            let comparison = AblationComparison::from_reports(&baseline, &without_scaffolds);
            Ok(without_scaffolds.with_comparison(comparison))
        } else {
            self.run_single_pass(suite, opts.disable_scaffolds, &TrialContext::default())
                .await
        }
    }

    pub(crate) async fn run_single_pass(
        &self,
        suite: &EvalSuiteManifest,
        disable_scaffolds: bool,
        context: &TrialContext,
    ) -> EvalResult<EvalSuiteReport> {
        let mut task_reports = Vec::with_capacity(suite.tasks.len());
        for task in &suite.tasks {
            let report = self.run_task(task, disable_scaffolds, context).await?;
            task_reports.push(report);
        }
        let mut report =
            EvalSuiteReport::from_tasks(suite.suite_name.clone(), disable_scaffolds, task_reports);
        report.refresh_audit_summary();
        Ok(report)
    }

    async fn run_task(
        &self,
        task: &EvalTaskManifest,
        disable_scaffolds: bool,
        context: &TrialContext,
    ) -> EvalResult<EvalTaskReport> {
        let case = match (&task.audit, &context.bench_dir) {
            (Some(reference), Some(bench_dir)) => Some(PreparedCase::load(reference, bench_dir)?),
            _ => None,
        };
        let mut trials = Vec::with_capacity(task.repeats);
        for repeat_index in 0..task.repeats {
            let (trial_dir, outcome, attempts) = self
                .run_attempt_with_retry(task, repeat_index, disable_scaffolds, case.as_ref())
                .await?;

            let mut missing_files = Vec::new();
            for rel in &task.expected.required_files {
                let candidate = trial_dir.work_dir.join(rel);
                if !candidate.exists() {
                    missing_files.push(rel.clone());
                }
            }

            // Audit trials are judged on their artefacts (findings file, patch, forge
            // proofs), not on the harness' own critic verdict: a budget exhausted in a
            // critic loop after the deliverables were written is still a deliverable.
            let audit = match &case {
                Some(case) => {
                    let (summary, final_message) = judge_trial(
                        &case.oracle,
                        &case.dir,
                        &trial_dir.work_dir,
                        &trial_dir.session_dir,
                    )
                    .await?;
                    if let Some(artifact_dir) = &context.artifact_dir {
                        let variant = context.variant.as_deref().unwrap_or("default");
                        let sanitized: String = task
                            .id
                            .chars()
                            .map(|c| {
                                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                    c
                                } else {
                                    '_'
                                }
                            })
                            .collect();
                        let dir = artifact_dir
                            .join(variant)
                            .join(format!("{sanitized}__r{}", repeat_index + 1));
                        let _ = store_artifacts(
                            &dir,
                            &trial_dir.work_dir,
                            &trial_dir.session_dir,
                            &summary,
                            &final_message,
                        );
                    }
                    Some(summary)
                }
                None => None,
            };

            let mut error = outcome.error;
            if audit.is_none() && error.is_none() && !task.expected.required_events.is_empty() {
                error = trajectory::check_required_events(
                    &trial_dir.session_dir.join("events.jsonl"),
                    &task.expected.required_events,
                )
                .await
                .err()
                .map(|err| err.to_string());
            }
            let verification_ok = !task.expected.must_pass_verification || outcome.verified;
            let legacy_passed = error.is_none() && verification_ok && missing_files.is_empty();
            let passed = match &audit {
                Some(summary) => summary.solve_passed,
                None => legacy_passed,
            };

            trials.push(EvalTrialReport {
                repeat_index,
                attempts,
                passed,
                verified: outcome.verified,
                missing_files,
                total_tokens: outcome.total_tokens,
                latency_ms: outcome.latency_ms,
                termination_kind: outcome.termination_kind,
                error,
                audit,
            });
        }

        let mut report = EvalTaskReport::from_trials(
            task.id.clone(),
            task.profile.clone(),
            task.model_profile.clone(),
            trials,
        );
        report.case = task.audit.as_ref().map(|audit| audit.case.clone());
        Ok(report)
    }
}
impl EvalRunner {
    /// Runs one repeat, re-running it when the harness reports a *transient* infrastructure
    /// error (rate limit, request timeout) instead of an agent outcome. Such a failure says
    /// nothing about the skill under test, so up to [`MAX_INFRA_RETRIES`] extra attempts are
    /// made on a fresh work tree after a cool-down. Returns the final trial directory, the
    /// outcome and the number of attempts.
    async fn run_attempt_with_retry(
        &self,
        task: &EvalTaskManifest,
        repeat_index: usize,
        disable_scaffolds: bool,
        case: Option<&PreparedCase>,
    ) -> EvalResult<(IsolatedTrialDir, EvalTrialOutcome, usize)> {
        let mut attempt = 1;
        loop {
            let trial_dir = IsolatedTrialDir::create(&task.id, repeat_index, disable_scaffolds)?;
            if let Some(case) = case {
                copy_contents(
                    &case.workspace(),
                    &trial_dir.work_dir,
                    CopyOptions::default(),
                    &[],
                )?;
                // A baseline commit lets the agent review its own patch with `git diff`.
                let _ = init_git_repo(&trial_dir.work_dir);
            }
            let req = EvalTrialRequest {
                task_id: task.id.clone(),
                repeat_index,
                profile: task.profile.clone(),
                model_profile: task.model_profile.clone(),
                profile_overlay: task.profile_overlay.clone(),
                prompt: task.prompt.clone(),
                mock_script: task.mock_script.clone(),
                work_dir: trial_dir.work_dir.clone(),
                session_dir: trial_dir.session_dir.clone(),
                disable_scaffolds,
            };

            let started = Instant::now();
            let outcome = match self.executor.run_trial(req).await {
                Ok(o) => o,
                Err(err) => EvalTrialOutcome {
                    verified: false,
                    total_tokens: 0,
                    latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    termination_kind: "error".to_owned(),
                    error: Some(err.to_string()),
                },
            };
            let transient = outcome
                .error
                .as_deref()
                .is_some_and(|err| TRANSIENT_MARKERS.iter().any(|marker| err.contains(marker)));
            if !transient || attempt > MAX_INFRA_RETRIES {
                return Ok((trial_dir, outcome, attempt));
            }
            attempt += 1;
            tokio::time::sleep(self.infra_backoff.saturating_mul(attempt as u32)).await;
        }
    }
}

/// Runs the Detect and (for vulnerable cases) Patch verifiers against one finished trial.
///
/// Also used offline to re-judge archived trials (see [`crate::rescore`]), so it only reads
/// the work tree and the trajectory file.
pub(crate) async fn judge_trial(
    case: &AuditCase,
    case_dir: &Path,
    work_dir: &Path,
    session_dir: &Path,
) -> EvalResult<(AuditTrialSummary, String)> {
    let (trajectory, final_message) =
        trajectory::parse(&session_dir.join("events.jsonl")).unwrap_or_default();
    let input = DetectInput::from_work_dir(work_dir, Some(final_message.clone()));
    let detect = crate::audit::evaluate(case, &input);
    let patch = if case.label == CaseLabel::Vulnerable {
        Some(verify_patch(case, case_dir, work_dir).await?)
    } else {
        None
    };
    let solve_passed = match case.label {
        CaseLabel::Vulnerable => {
            detect.detect_passed && patch.as_ref().is_some_and(PatchOutcome::is_valid)
        }
        CaseLabel::Hardened => detect.detect_passed,
    };
    let summary = AuditTrialSummary {
        case_id: case.case_id.clone(),
        label: case.label,
        mechanism: case.mechanism.clone(),
        solve_passed,
        detect,
        patch,
        trajectory,
    };
    Ok((summary, final_message))
}

/// Creates a git repository with one baseline commit of the seeded workspace (best effort).
fn init_git_repo(work_dir: &Path) -> EvalResult<()> {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args([
                "-c",
                "user.name=qioqio",
                "-c",
                "user.email=qioqio@localhost",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(work_dir)
            .stdin(std::process::Stdio::null())
            .output()
    };
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"][..],
        &["commit", "-q", "--allow-empty", "-m", "audit baseline"][..],
    ] {
        let output = git(args)?;
        if !output.status.success() {
            return Err(EvalError::Io(std::io::Error::other(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ))));
        }
    }
    Ok(())
}

/// Archives what a diagnosis needs: the raw trajectory, the findings file, the final message,
/// the verifier verdict and the agent's `src/` and `test/poc/` trees. Best effort.
fn store_artifacts(
    dir: &Path,
    work_dir: &Path,
    session_dir: &Path,
    summary: &AuditTrialSummary,
    final_message: &str,
) -> EvalResult<()> {
    std::fs::create_dir_all(dir)?;
    let _ = std::fs::copy(session_dir.join("events.jsonl"), dir.join("events.jsonl"));
    for name in [
        crate::audit::FINDINGS_FILE,
        "audit_report.json",
        "findings.json",
    ] {
        let source = work_dir.join(name);
        if source.is_file() {
            std::fs::copy(&source, dir.join(name))?;
            break;
        }
    }
    std::fs::write(dir.join("final_message.md"), final_message)?;
    std::fs::write(
        dir.join("trial.json"),
        serde_json::to_string_pretty(summary)?,
    )?;
    if work_dir.join("src").is_dir() {
        copy_contents(
            &work_dir.join("src"),
            &dir.join("src_after"),
            CopyOptions::default(),
            &[],
        )?;
    }
    for poc in list_files(work_dir, crate::audit_patch::POC_DIR) {
        let target = dir.join("test_poc").join(&poc);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(work_dir.join(&poc), target)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
