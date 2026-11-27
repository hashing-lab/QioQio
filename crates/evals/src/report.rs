use std::fmt::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::EvalResult;
use crate::suite::CURRENT_EVAL_SCHEMA_VERSION;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalTrialReport {
    pub repeat_index: usize,
    pub passed: bool,
    pub verified: bool,
    #[serde(default)]
    pub missing_files: Vec<String>,
    pub total_tokens: u64,
    pub latency_ms: u64,
    pub termination_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvalTaskReport {
    pub id: String,
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_profile: Option<String>,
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
        let delta_tokens =
            i64::try_from(no_scaf_sum.total_tokens).unwrap_or(i64::MAX)
                - i64::try_from(base_sum.total_tokens).unwrap_or(i64::MAX);
        let delta_latency_ms =
            i64::try_from(no_scaf_sum.latency_ms).unwrap_or(i64::MAX)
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
        }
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
        let _ = writeln!(
            out,
            "|---|---|---:|---:|---:|---:|---:|---:|"
        );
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
        if let Some(cmp) = &self.comparison {
            let _ = writeln!(out);
            let _ = writeln!(out, "## Deletion Test Comparison (Baseline vs No-Scaffolds)");
            let _ = writeln!(out);
            let _ = writeln!(out, "| Variant | Pass@1 | pass^k | Total Tokens | Latency (ms) |");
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
