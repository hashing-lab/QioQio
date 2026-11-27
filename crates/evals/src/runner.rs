use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use async_trait::async_trait;

use crate::error::EvalResult;
use crate::report::{AblationComparison, EvalSuiteReport, EvalTaskReport, EvalTrialReport};
use crate::suite::{EvalSuiteManifest, EvalTaskManifest};

static EVAL_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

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
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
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

pub struct EvalRunner {
    executor: Arc<dyn EvalTrialExecutor>,
}

impl EvalRunner {
    pub fn new(executor: Arc<dyn EvalTrialExecutor>) -> Self {
        Self { executor }
    }

    pub async fn run_suite(
        &self,
        suite: &EvalSuiteManifest,
        opts: EvalRunOptions,
    ) -> EvalResult<EvalSuiteReport> {
        if opts.compare_deletion {
            let baseline = self.run_single_pass(suite, false).await?;
            let without_scaffolds = self.run_single_pass(suite, true).await?;
            let comparison = AblationComparison::from_reports(&baseline, &without_scaffolds);
            Ok(without_scaffolds.with_comparison(comparison))
        } else {
            self.run_single_pass(suite, opts.disable_scaffolds).await
        }
    }

    async fn run_single_pass(
        &self,
        suite: &EvalSuiteManifest,
        disable_scaffolds: bool,
    ) -> EvalResult<EvalSuiteReport> {
        let mut task_reports = Vec::with_capacity(suite.tasks.len());
        for task in &suite.tasks {
            let report = self.run_task(task, disable_scaffolds).await?;
            task_reports.push(report);
        }
        Ok(EvalSuiteReport::from_tasks(
            suite.suite_name.clone(),
            disable_scaffolds,
            task_reports,
        ))
    }

    async fn run_task(
        &self,
        task: &EvalTaskManifest,
        disable_scaffolds: bool,
    ) -> EvalResult<EvalTaskReport> {
        let mut trials = Vec::with_capacity(task.repeats);
        for repeat_index in 0..task.repeats {
            let trial_dir = IsolatedTrialDir::create(&task.id, repeat_index, disable_scaffolds)?;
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

            let mut missing_files = Vec::new();
            for rel in &task.expected.required_files {
                let candidate = trial_dir.work_dir.join(rel);
                if !candidate.exists() {
                    missing_files.push(rel.clone());
                }
            }

            let verification_ok = !task.expected.must_pass_verification || outcome.verified;
            let passed = outcome.error.is_none() && verification_ok && missing_files.is_empty();

            trials.push(EvalTrialReport {
                repeat_index,
                passed,
                verified: outcome.verified,
                missing_files,
                total_tokens: outcome.total_tokens,
                latency_ms: outcome.latency_ms,
                termination_kind: outcome.termination_kind,
                error: outcome.error,
            });
        }

        Ok(EvalTaskReport::from_trials(
            task.id.clone(),
            task.profile.clone(),
            task.model_profile.clone(),
            trials,
        ))
    }
}
