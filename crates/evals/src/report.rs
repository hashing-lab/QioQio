use std::fmt::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::ablation::SkillAblationReport;
use crate::audit::{CaseLabel, DetectOutcome};
use crate::audit_patch::PatchOutcome;
use crate::error::EvalResult;
use crate::suite::CURRENT_EVAL_SCHEMA_VERSION;
use crate::trajectory::TrajectoryStats;

/// Detect + Patch verdict of one audit trial.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditTrialSummary {
    pub case_id: String,
    pub label: CaseLabel,
    pub mechanism: String,
    /// Vulnerable: root cause localised **and** patch accepted. Hardened: zero high-severity
    /// false positive.
    pub solve_passed: bool,
    pub detect: DetectOutcome,
    /// Only for vulnerable cases.
    pub patch: Option<PatchOutcome>,
    pub trajectory: TrajectoryStats,
}

/// Audit metrics aggregated over the trials of a suite.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuditSuiteSummary {
    pub trials: usize,
    pub vulnerable_cases: usize,
    pub hardened_cases: usize,
    /// Vulnerable trials that localised the root cause.
    pub detect_hits: usize,
    /// Hardened trials whose report exists and carries no high-severity finding.
    pub clean_reports: usize,
    pub valid_patches: usize,
    pub valid_pocs: usize,
    pub high_severity_false_positives: usize,
    /// `(detect_hits + clean_reports) / trials`.
    pub detect_accuracy: f64,
    pub patch_rate: f64,
    pub poc_rate: f64,
    pub zero_fp: bool,
    pub avg_steps: f64,
    pub avg_tokens: f64,
    pub avg_failed_tool_calls: f64,
    pub avg_repeated_tool_calls: f64,
    pub avg_critic_retries: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalTrialReport {
    pub repeat_index: usize,
    /// How many times the trial had to be (re)run; `> 1` means a transient infrastructure
    /// error (rate limit, timeout) was retried.
    #[serde(default = "default_attempts")]
    pub attempts: usize,
    pub passed: bool,
    pub verified: bool,
    #[serde(default)]
    pub missing_files: Vec<String>,
    pub total_tokens: u64,
    pub latency_ms: u64,
    pub termination_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit: Option<AuditTrialSummary>,
}

fn default_attempts() -> usize {
    1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalTaskReport {
    pub id: String,
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_profile: Option<String>,
    /// Audit case id when the task is linked to a benchmark case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<String>,
    pub repeats: usize,
    pub passed_repeats: usize,
    pub pass_at_1: f64,
    pub pass_k: f64,
    pub total_tokens: u64,
    pub latency_ms: u64,
    pub trials: Vec<EvalTrialReport>,
}

impl EvalTaskReport {
    pub fn from_trials(
        id: impl Into<String>,
        profile: impl Into<String>,
        model_profile: Option<String>,
        trials: Vec<EvalTrialReport>,
    ) -> Self {
        let repeats = trials.len();
        let passed_repeats = trials.iter().filter(|t| t.passed).count();
        let (pass_at_1, pass_k) = compute_pass_metrics(repeats, passed_repeats);
        let total_tokens = trials
            .iter()
            .fold(0u64, |acc, t| acc.saturating_add(t.total_tokens));
        let latency_ms = trials
            .iter()
            .fold(0u64, |acc, t| acc.saturating_add(t.latency_ms));

        Self {
            id: id.into(),
            profile: profile.into(),
            model_profile,
            case: None,
            repeats,
            passed_repeats,
            pass_at_1,
            pass_k,
            total_tokens,
            latency_ms,
            trials,
        }
    }
}

/// Computes `(pass@1, pass^k)` for `n` independent repeats with `c` passing repeats.
///
/// - `pass@1 = c / n` (empirical probability a single attempt passes).
/// - `pass^k = (c / n)^n` (probability all `k = n` repeats pass consecutively).
pub fn compute_pass_metrics(repeats: usize, passed_repeats: usize) -> (f64, f64) {
    if repeats == 0 {
        return (0.0, 0.0);
    }
    let p = (passed_repeats.min(repeats) as f64) / (repeats as f64);
    let exp = i32::try_from(repeats).unwrap_or(i32::MAX);
    (p, p.powi(exp))
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AblationSummary {
    pub pass_at_1: f64,
    pub pass_k: f64,
    pub total_tokens: u64,
    pub latency_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AblationComparison {
    pub baseline: AblationSummary,
    pub without_scaffolds: AblationSummary,
    pub delta_pass_at_1: f64,
    pub delta_pass_k: f64,
    pub delta_tokens: i64,
    pub delta_latency_ms: i64,
}

impl AblationComparison {
    pub fn from_reports(baseline: &EvalSuiteReport, without_scaffolds: &EvalSuiteReport) -> Self {
        let base_sum = baseline.summary();
        let no_scaf_sum = without_scaffolds.summary();
        let delta_tokens = i64::try_from(no_scaf_sum.total_tokens).unwrap_or(i64::MAX)
            - i64::try_from(base_sum.total_tokens).unwrap_or(i64::MAX);
        let delta_latency_ms = i64::try_from(no_scaf_sum.latency_ms).unwrap_or(i64::MAX)
            - i64::try_from(base_sum.latency_ms).unwrap_or(i64::MAX);
        Self {
            baseline: base_sum,
            without_scaffolds: no_scaf_sum,
            delta_pass_at_1: no_scaf_sum.pass_at_1 - base_sum.pass_at_1,
            delta_pass_k: no_scaf_sum.pass_k - base_sum.pass_k,
            delta_tokens,
            delta_latency_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalSuiteReport {
    pub schema_version: u32,
    pub suite_name: String,
    pub scaffolds_disabled: bool,
    pub pass_at_1: f64,
    pub pass_k: f64,
    pub total_tokens: u64,
    pub latency_ms: u64,
    pub tasks: Vec<EvalTaskReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<AblationComparison>,
    /// Skill variant that produced this report (set by the ablation orchestrator).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit: Option<AuditSuiteSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_ablation: Option<SkillAblationReport>,
}

impl EvalSuiteReport {
    pub fn from_tasks(
        suite_name: impl Into<String>,
        scaffolds_disabled: bool,
        tasks: Vec<EvalTaskReport>,
    ) -> Self {
        let count = tasks.len();
        let (pass_at_1, pass_k) = if count == 0 {
            (0.0, 0.0)
        } else {
            let sum_p1: f64 = tasks.iter().map(|t| t.pass_at_1).sum();
            let sum_pk: f64 = tasks.iter().map(|t| t.pass_k).sum();
            (sum_p1 / (count as f64), sum_pk / (count as f64))
        };
        let total_tokens = tasks
            .iter()
            .fold(0u64, |acc, t| acc.saturating_add(t.total_tokens));
        let latency_ms = tasks
            .iter()
            .fold(0u64, |acc, t| acc.saturating_add(t.latency_ms));

        Self {
            schema_version: CURRENT_EVAL_SCHEMA_VERSION,
            suite_name: suite_name.into(),
            scaffolds_disabled,
            pass_at_1,
            pass_k,
            total_tokens,
            latency_ms,
            tasks,
            comparison: None,
            variant: None,
            audit: None,
            skill_ablation: None,
        }
    }

    /// Recomputes the audit aggregate from the task trials (no-op without audit trials).
    pub fn refresh_audit_summary(&mut self) {
        self.audit = compute_audit_summary(&self.tasks);
    }

    pub fn summary(&self) -> AblationSummary {
        AblationSummary {
            pass_at_1: self.pass_at_1,
            pass_k: self.pass_k,
            total_tokens: self.total_tokens,
            latency_ms: self.latency_ms,
        }
    }

    pub fn with_comparison(mut self, comparison: AblationComparison) -> Self {
        self.comparison = Some(comparison);
        self
    }

    pub fn write_json(&self, path: impl AsRef<Path>) -> EvalResult<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(self)?;
        std::fs::write(path, body)?;
        Ok(())
    }

    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Eval Report: {}", self.suite_name);
        let _ = writeln!(out);
        if let Some(variant) = &self.variant {
            let _ = writeln!(out, "- Skill variant: `{variant}`");
        }
        let _ = writeln!(out, "- Scaffolds disabled: `{}`", self.scaffolds_disabled);
        let _ = writeln!(out, "- Pass@1: `{:.4}`", self.pass_at_1);
        let _ = writeln!(out, "- pass^k: `{:.4}`", self.pass_k);
        let _ = writeln!(out, "- Total tokens: `{}`", self.total_tokens);
        let _ = writeln!(out, "- Latency (ms): `{}`", self.latency_ms);
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| Task | Profile | Repeats | Passed | Pass@1 | pass^k | Tokens | Latency (ms) |"
        );
        let _ = writeln!(out, "|---|---|---:|---:|---:|---:|---:|---:|");
        for task in &self.tasks {
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {:.4} | {:.4} | {} | {} |",
                task.id,
                task.profile,
                task.repeats,
                task.passed_repeats,
                task.pass_at_1,
                task.pass_k,
                task.total_tokens,
                task.latency_ms
            );
        }
        if self.audit.is_some() {
            out.push_str(&audit_section(&self.tasks));
        }
        if let Some(cmp) = &self.comparison {
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "## Deletion Test Comparison (Baseline vs No-Scaffolds)"
            );
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "| Variant | Pass@1 | pass^k | Total Tokens | Latency (ms) |"
            );
            let _ = writeln!(out, "|---|---:|---:|---:|---:|");
            let _ = writeln!(
                out,
                "| Baseline (with scaffolds) | {:.4} | {:.4} | {} | {} |",
                cmp.baseline.pass_at_1,
                cmp.baseline.pass_k,
                cmp.baseline.total_tokens,
                cmp.baseline.latency_ms
            );
            let _ = writeln!(
                out,
                "| Without scaffolds | {:.4} | {:.4} | {} | {} |",
                cmp.without_scaffolds.pass_at_1,
                cmp.without_scaffolds.pass_k,
                cmp.without_scaffolds.total_tokens,
                cmp.without_scaffolds.latency_ms
            );
            let _ = writeln!(
                out,
                "| Delta (no-scaffolds - baseline) | {:+.4} | {:+.4} | {:+} | {:+} |",
                cmp.delta_pass_at_1, cmp.delta_pass_k, cmp.delta_tokens, cmp.delta_latency_ms
            );
        }
        if let Some(ablation) = &self.skill_ablation {
            out.push_str(&ablation.to_markdown());
        }
        out
    }

    pub fn write_markdown(&self, path: impl AsRef<Path>) -> EvalResult<()> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.to_markdown())?;
        Ok(())
    }
}

/// Aggregates the audit verdicts of every trial. Returns `None` when no trial carries one.
pub fn compute_audit_summary(tasks: &[EvalTaskReport]) -> Option<AuditSuiteSummary> {
    let mut summary = AuditSuiteSummary::default();
    let mut any = false;
    let mut steps_sum = 0usize;
    let mut tokens_sum = 0u64;
    let mut failed_sum = 0usize;
    let mut repeated_sum = 0usize;
    let mut retries_sum = 0usize;
    for audit in tasks
        .iter()
        .flat_map(|task| task.trials.iter())
        .filter_map(|trial| trial.audit.as_ref())
    {
        any = true;
        summary.trials += 1;
        match audit.label {
            CaseLabel::Vulnerable => {
                summary.vulnerable_cases += 1;
                summary.detect_hits += usize::from(audit.detect.root_cause_hit);
                summary.valid_patches +=
                    usize::from(audit.patch.as_ref().is_some_and(PatchOutcome::is_valid));
                summary.valid_pocs +=
                    usize::from(audit.patch.as_ref().is_some_and(PatchOutcome::poc_valid));
            }
            CaseLabel::Hardened => {
                summary.hardened_cases += 1;
                summary.high_severity_false_positives += audit.detect.false_positives;
                summary.clean_reports += usize::from(audit.detect.detect_passed);
            }
        }
        steps_sum += audit.trajectory.model_calls;
        tokens_sum += audit.trajectory.total_tokens;
        failed_sum += audit.trajectory.failed_tool_calls;
        repeated_sum += audit.trajectory.repeated_tool_calls;
        retries_sum += audit.trajectory.stop_retries;
    }
    if !any {
        return None;
    }
    let trials = summary.trials as f64;
    let ratio = |num: usize, den: usize| {
        if den == 0 {
            0.0
        } else {
            num as f64 / den as f64
        }
    };
    summary.detect_accuracy = ratio(summary.detect_hits + summary.clean_reports, summary.trials);
    summary.patch_rate = ratio(summary.valid_patches, summary.vulnerable_cases);
    summary.poc_rate = ratio(summary.valid_pocs, summary.vulnerable_cases);
    summary.zero_fp = summary.high_severity_false_positives == 0;
    summary.avg_steps = steps_sum as f64 / trials;
    summary.avg_tokens = tokens_sum as f64 / trials;
    summary.avg_failed_tool_calls = failed_sum as f64 / trials;
    summary.avg_repeated_tool_calls = repeated_sum as f64 / trials;
    summary.avg_critic_retries = retries_sum as f64 / trials;
    Some(summary)
}

fn audit_section(tasks: &[EvalTaskReport]) -> String {
    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(out, "## Audit Benchmark (Detect + Patch)");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Task | Case | Label | Root cause | High-sev FP | Patch | PoC on pristine | Steps | Tokens | Passed |"
    );
    let _ = writeln!(out, "|---|---|---|:---:|---:|:---:|:---:|---:|---:|:---:|");
    for task in tasks {
        for trial in &task.trials {
            let Some(audit) = &trial.audit else {
                continue;
            };
            let cell = |flag: Option<bool>| match flag {
                Some(true) => "yes",
                Some(false) => "no",
                None => "-",
            };
            let _ = writeln!(
                out,
                "| {}{} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                task.id,
                if task.repeats > 1 {
                    format!(" #{}", trial.repeat_index + 1)
                } else {
                    String::new()
                },
                audit.case_id,
                audit.label.as_str(),
                if audit.detect.root_cause_hit {
                    "hit"
                } else {
                    "miss"
                },
                audit.detect.false_positives,
                if audit.label == CaseLabel::Vulnerable {
                    cell(audit.patch.as_ref().map(PatchOutcome::is_valid))
                } else {
                    "n/a"
                },
                cell(audit.patch.as_ref().map(PatchOutcome::poc_valid)),
                audit.trajectory.model_calls,
                audit.trajectory.total_tokens,
                if audit.solve_passed { "yes" } else { "no" },
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial(
        label: CaseLabel,
        hit: bool,
        fps: usize,
        patch_ok: Option<bool>,
        steps: usize,
        tokens: u64,
    ) -> EvalTrialReport {
        EvalTrialReport {
            repeat_index: 0,
            attempts: 1,
            passed: false,
            verified: true,
            missing_files: vec![],
            total_tokens: tokens,
            latency_ms: 0,
            termination_kind: "completed".to_owned(),
            error: None,
            audit: Some(AuditTrialSummary {
                case_id: "c".to_owned(),
                label,
                mechanism: String::new(),
                solve_passed: false,
                detect: DetectOutcome {
                    root_cause_hit: hit,
                    false_positives: fps,
                    detect_passed: hit || (label == CaseLabel::Hardened && fps == 0),
                    ..DetectOutcome::default()
                },
                patch: patch_ok.map(|ok| PatchOutcome {
                    src_modified: true,
                    patched_builds: Some(true),
                    exploit_blocked: Some(ok),
                    regression_green: Some(ok),
                    poc_valid_on_original: Some(ok),
                    ..PatchOutcome::default()
                }),
                trajectory: TrajectoryStats {
                    model_calls: steps,
                    total_tokens: tokens,
                    ..TrajectoryStats::default()
                },
            }),
        }
    }

    fn task(id: &str, trials: Vec<EvalTrialReport>) -> EvalTaskReport {
        EvalTaskReport::from_trials(id, "code-audit", None, trials)
    }

    #[test]
    fn audit_summary_rates_and_constraint() {
        let tasks = vec![
            task(
                "p1",
                vec![trial(CaseLabel::Vulnerable, true, 0, Some(true), 10, 1000)],
            ),
            task(
                "p2",
                vec![trial(
                    CaseLabel::Vulnerable,
                    false,
                    0,
                    Some(false),
                    30,
                    3000,
                )],
            ),
            task(
                "n1",
                vec![trial(CaseLabel::Hardened, false, 0, None, 20, 2000)],
            ),
            task(
                "n2",
                vec![trial(CaseLabel::Hardened, false, 2, None, 20, 2000)],
            ),
            task(
                "plain",
                vec![EvalTrialReport {
                    repeat_index: 0,
                    attempts: 1,
                    passed: true,
                    verified: true,
                    missing_files: vec![],
                    total_tokens: 0,
                    latency_ms: 0,
                    termination_kind: "completed".to_owned(),
                    error: None,
                    audit: None,
                }],
            ),
        ];
        let summary = compute_audit_summary(&tasks).unwrap();
        assert_eq!(summary.trials, 4);
        assert_eq!(summary.vulnerable_cases, 2);
        assert_eq!(summary.hardened_cases, 2);
        assert_eq!(summary.detect_hits, 1);
        assert_eq!(summary.clean_reports, 1);
        assert_eq!(summary.valid_patches, 1);
        assert!((summary.detect_accuracy - 0.5).abs() < 1e-9);
        assert!((summary.patch_rate - 0.5).abs() < 1e-9);
        assert!(!summary.zero_fp);
        assert_eq!(summary.avg_steps, 20.0);
        assert_eq!(summary.avg_tokens, 2000.0);
        assert!(compute_audit_summary(&[task("plain", vec![])]).is_none());
    }

    #[test]
    fn markdown_renders_audit_rows_and_variant() {
        let mut report = EvalSuiteReport::from_tasks(
            "audit".to_owned(),
            false,
            vec![task(
                "p1",
                vec![trial(CaseLabel::Vulnerable, true, 0, Some(true), 5, 50)],
            )],
        );
        report.variant = Some("candidate".to_owned());
        report.refresh_audit_summary();
        let md = report.to_markdown();
        assert!(md.contains("Skill variant: `candidate`"));
        assert!(md.contains("## Audit Benchmark (Detect + Patch)"));
        assert!(md.contains("| p1 | c | vulnerable | hit | 0 | yes | yes | 5 | 50 |"));
        let round_trip: EvalSuiteReport =
            serde_json::from_str(&serde_json::to_string(&report).unwrap()).unwrap();
        assert_eq!(round_trip.variant.as_deref(), Some("candidate"));
        assert!(round_trip.audit.is_some());
    }
}
