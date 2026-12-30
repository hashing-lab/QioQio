use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use qioqio_core::SandboxKind;
use qioqio_evals::{
    EvalRunOptions, EvalRunner, EvalSuiteManifest, EvalTrialExecutor, EvalTrialOutcome,
    EvalTrialRequest,
};
use qioqio_profiles::CliOverrides;
use serde_json::Value;

use crate::commands::{EvalArgs, EvalOutputFormat, RunArgs};
use crate::progress::ProgressReporter;
use super::exec_run::exec_run;
use super::profile::{load_effective_profile, resolve_profiles_dir};

async fn ensure_eval_git_repo(work_dir: &Path) -> Result<()> {
    if work_dir.join(".git").exists() {
        return Ok(());
    }
    let gitignore_path = work_dir.join(".gitignore");
    let existing = std::fs::read_to_string(&gitignore_path).unwrap_or_default();
    if !existing.lines().any(|l| l.trim() == ".qioqio/") {
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(".qioqio/\n");
        std::fs::write(&gitignore_path, updated)?;
    }

    async fn run_git_cmd(dir: &Path, args: &[&str]) -> Result<()> {
        let out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .await
            .with_context(|| format!("spawn git {}", args.join(" ")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            bail!("git {} failed: {stderr}", args.join(" "));
        }
        Ok(())
    }

    run_git_cmd(work_dir, &["init", "-b", "main"]).await?;
    run_git_cmd(work_dir, &["config", "user.name", "qioqio"]).await?;
    run_git_cmd(work_dir, &["config", "user.email", "qioqio@localhost"]).await?;
    run_git_cmd(work_dir, &["add", "-A"]).await?;
    run_git_cmd(
        work_dir,
        &[
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "init eval trial",
        ],
    )
    .await?;
    Ok(())
}

struct CliTrialExecutor {
    profiles_dir: Option<PathBuf>,
    progress: Arc<ProgressReporter>,
}

#[async_trait]
impl EvalTrialExecutor for CliTrialExecutor {
    async fn run_trial(&self, req: EvalTrialRequest) -> qioqio_evals::EvalResult<EvalTrialOutcome> {
        let started = Instant::now();
        let latency_ms = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let task_id = req.task_id.clone();
        let repeat_index = req.repeat_index;
        let disable_scaffolds = req.disable_scaffolds;

        let profiles_dir = resolve_profiles_dir(self.profiles_dir.as_deref());
        let overlays: Vec<PathBuf> = req.profile_overlay.iter().cloned().collect();
        let overrides = CliOverrides {
            disable_scaffolds: req.disable_scaffolds.then_some(true),
            ..CliOverrides::default()
        };
        if let Ok(resolved_profile) = load_effective_profile(
            &profiles_dir,
            req.model_profile.as_deref(),
            Some(&req.profile),
            &overlays,
            Some(&overrides),
        ) && resolved_profile.sandbox.kind == SandboxKind::GitWorktree
            && let Err(err) = ensure_eval_git_repo(&req.work_dir).await
        {
            let out = EvalTrialOutcome {
                verified: false,
                total_tokens: 0,
                latency_ms: latency_ms(),
                termination_kind: "error".to_owned(),
                error: Some(err.to_string()),
            };
            self.progress
                .emit_eval_trial(&task_id, repeat_index, disable_scaffolds, &out);
            return Ok(out);
        }

        let run_args = RunArgs {
            no_sandbox: false,
            profile: req.profile,
            model_profile: req.model_profile,
            profile_overlays: overlays,
            profiles_dir: self.profiles_dir.clone(),
            prompt: req.prompt,
            positional_prompt: None,
            steering: Vec::new(),
            follow_ups: Vec::new(),
            workdir: req.work_dir,
            mock_script: req.mock_script,
            disable_scaffolds: req.disable_scaffolds,
            session_dir: Some(req.session_dir),
            resume: None,
            resume_at: None,
            model: None,
            provider: None,
            context_window: None,
            compaction_trigger_pct: None,
            compaction_token_threshold: None,
            sandbox: None,
            topology: None,
            max_steps: None,
            max_tokens: None,
            max_wall_secs: None,
            set_overrides: Vec::new(),
            unset_overrides: Vec::new(),
            json: true,
            stream_json: false,
            progress: false,
            no_progress: true,
            untrusted_repo: false,
            add_dirs: Vec::new(),
            mcp_configs: Vec::new(),
            work_mode: crate::commands::WorkModeArg::Act,
            web_research: false,
            no_web_research: false,
        };

        let trial_outcome = match exec_run(run_args).await {
            Ok(outcome) => {
                let termination_kind = serde_json::to_value(&outcome.termination)
                    .ok()
                    .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned());
                EvalTrialOutcome {
                    verified: outcome.verified,
                    total_tokens: outcome.usage.total_tokens(),
                    latency_ms: latency_ms(),
                    termination_kind,
                    error: None,
                }
            }
            Err(err) => EvalTrialOutcome {
                verified: false,
                total_tokens: 0,
                latency_ms: latency_ms(),
                termination_kind: "error".to_owned(),
                error: Some(err.to_string()),
            },
        };
        self.progress.emit_eval_trial(
            &task_id,
            repeat_index,
            disable_scaffolds,
            &trial_outcome,
        );
        Ok(trial_outcome)
    }
}

pub async fn exec_eval(args: EvalArgs) -> Result<(Value, String)> {
    let progress = Arc::new(ProgressReporter::new_stderr(args.effective_progress(), 0));
    let suite = EvalSuiteManifest::from_file(&args.suite)?;
    let runner = EvalRunner::new(Arc::new(CliTrialExecutor {
        profiles_dir: args.profiles_dir.clone(),
        progress: Arc::clone(&progress),
    }));
    let report = runner
        .run_suite(
            &suite,
            EvalRunOptions {
                disable_scaffolds: args.disable_scaffolds,
                compare_deletion: args.compare_deletion,
            },
        )
        .await?;

    progress.emit_eval_summary(
        &report.suite_name,
        report.pass_at_1,
        report.pass_k,
        report.total_tokens,
    );

    if let Some(out_path) = &args.out {
        match args.effective_output_format() {
            EvalOutputFormat::Json => report.write_json(out_path)?,
            EvalOutputFormat::Markdown => report.write_markdown(out_path)?,
        }
    }

    let md = report.to_markdown();
    let json_val = serde_json::to_value(&report)?;
    Ok((json_val, md))
}
