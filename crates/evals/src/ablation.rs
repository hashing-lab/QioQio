//! Skill-ablation report: per-variant audit metrics, the GEPA comparison and the skills
//! staging used by the orchestrator (see [`crate::orchestrator`] for the process model).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{EvalError, EvalResult};
use crate::gepa::{self, GepaComparison};
use crate::report::{AuditSuiteSummary, EvalSuiteReport};
use crate::suite::{SkillAblationSpec, SkillVariant};
use crate::workspace::{CopyOptions, copy_contents, sorted_entries};

/// One benchmark task as seen through a variant.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskAuditRow {
    pub task_id: String,
    pub case_id: String,
    pub label: String,
    pub mechanism: String,
    pub root_cause_hit: bool,
    pub false_positives: usize,
    pub patch_valid: Option<bool>,
    pub poc_valid: Option<bool>,
    pub solve_passed: bool,
    pub steps: usize,
    pub tokens: u64,
    /// Successful `skill_load` calls in the trial.
    pub skill_loads: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AblationVariant {
    pub id: String,
    pub summary: AuditSuiteSummary,
    pub tasks: Vec<TaskAuditRow>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillAblationReport {
    pub variants: Vec<AblationVariant>,
    pub gepa: GepaComparison,
    /// `variant/task` pairs that produced no report (crashed or not yet run) for every
    /// variant that did produce at least one report.
    #[serde(default)]
    pub missing: Vec<String>,
}

impl SkillAblationReport {
    /// Builds the comparison from per-variant reports. Tasks repeated across reports of the
    /// same variant (sharded runs) are merged by task id, first occurrence wins.
    pub fn build(
        spec: &SkillAblationSpec,
        reports: &[EvalSuiteReport],
        task_ids: &[String],
    ) -> Self {
        let mut variants = Vec::new();
        let mut missing = Vec::new();
        for variant in &spec.variants {
            let matching: Vec<&EvalSuiteReport> = reports
                .iter()
                .filter(|r| r.variant.as_deref() == Some(variant.id.as_str()))
                .collect();
            if matching.is_empty() {
                continue;
            }
            let mut merged = matching[0].clone();
            for other in &matching[1..] {
                for task in &other.tasks {
                    if !merged.tasks.iter().any(|t| t.id == task.id) {
                        merged.tasks.push(task.clone());
                    }
                }
            }
            merged.refresh_audit_summary();
            let summary = merged.audit.clone().unwrap_or_default();
            let tasks = merged.tasks.iter().filter_map(audit_row).collect();
            for task_id in task_ids {
                if !merged.tasks.iter().any(|task| &task.id == task_id) {
                    missing.push(format!("{}/{}", variant.id, task_id));
                }
            }
            variants.push(AblationVariant {
                id: variant.id.clone(),
                summary,
                tasks,
            });
        }
        let metrics = variants
            .iter()
            .map(|v| gepa::CandidateMetrics::from_summary(&v.id, &v.summary))
            .collect::<Vec<_>>();
        Self {
            variants,
            gepa: gepa::compare(&metrics),
            missing,
        }
    }

    pub fn to_markdown(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out);
        let _ = writeln!(out, "## Skill Ablation (GEPA Pareto)");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| Variant | Tasks | Vulnerable | Hardened | Root-cause hits | Clean hardened | Valid patch | Valid PoC | High-sev FP | Zero-FP | Detect acc. | Patch rate | PoC rate | Avg steps | Avg tokens |"
        );
        let _ = writeln!(
            out,
            "|---|---:|---:|---:|---:|---:|---:|---:|---:|:---:|---:|---:|---:|---:|---:|"
        );
        for variant in &self.variants {
            let s = &variant.summary;
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.0}% | {:.0}% | {:.0}% | {:.1} | {:.0} |",
                variant.id,
                s.trials,
                s.vulnerable_cases,
                s.hardened_cases,
                s.detect_hits,
                s.clean_reports,
                s.valid_patches,
                s.valid_pocs,
                s.high_severity_false_positives,
                if s.zero_fp { "yes" } else { "no" },
                s.detect_accuracy * 100.0,
                s.patch_rate * 100.0,
                s.poc_rate * 100.0,
                s.avg_steps,
                s.avg_tokens,
            );
        }
        out.push_str(&self.gepa.to_markdown());
        if !self.missing.is_empty() {
            let _ = writeln!(
                out,
                "\n⚠ shards without a report ({}): {}",
                self.missing.len(),
                self.missing.join(", ")
            );
        }
        for variant in &self.variants {
            let _ = writeln!(out);
            let _ = writeln!(out, "### `{}` per task", variant.id);
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "| Task | Case | Label | Root cause | High-sev FP | Patch | PoC | Skill loads | Steps | Tokens | Solved |"
            );
            let _ = writeln!(
                out,
                "|---|---|---|:---:|---:|:---:|:---:|---:|---:|---:|:---:|"
            );
            for row in &variant.tasks {
                let cell = |flag: Option<bool>| match flag {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "-",
                };
                let _ = writeln!(
                    out,
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                    row.task_id,
                    row.case_id,
                    row.label,
                    if row.root_cause_hit { "hit" } else { "miss" },
                    row.false_positives,
                    cell(row.patch_valid),
                    cell(row.poc_valid),
                    row.skill_loads,
                    row.steps,
                    row.tokens,
                    if row.solve_passed { "yes" } else { "no" },
                );
            }
        }
        out
    }
}

fn audit_row(task: &crate::report::EvalTaskReport) -> Option<TaskAuditRow> {
    let trial = task.trials.iter().find_map(|t| t.audit.as_ref())?;
    Some(TaskAuditRow {
        task_id: task.id.clone(),
        case_id: trial.case_id.clone(),
        label: trial.label.as_str().to_owned(),
        mechanism: trial.mechanism.clone(),
        root_cause_hit: trial.detect.root_cause_hit,
        false_positives: trial.detect.false_positives,
        patch_valid: trial
            .patch
            .as_ref()
            .map(crate::audit_patch::PatchOutcome::is_valid),
        poc_valid: trial
            .patch
            .as_ref()
            .map(crate::audit_patch::PatchOutcome::poc_valid),
        solve_passed: trial.solve_passed,
        steps: trial.trajectory.model_calls,
        tokens: trial.trajectory.total_tokens,
        skill_loads: trial.trajectory.skill_loads,
    })
}

/// Builds the skills root for one variant under `stage_root/<variant>` and returns it.
///
/// Every exposed skill is **copied** into the staging directory. Copies (not symlinks) are
/// required: `skill_load` canonicalises the appendix path and the skill directory and rejects
/// anything that resolves outside the latter, so a symlinked file pointing back at the
/// repository fails that check. Real copies also let a variant drop individual components
/// (a reference, a script) for component-wise ablation. `skills_dir = None` yields an empty
/// directory: the bare variant.
pub fn stage_skills(
    stage_root: &Path,
    variant: &SkillVariant,
    removed: &[PathBuf],
) -> EvalResult<PathBuf> {
    let stage = stage_root.join(&variant.id);
    std::fs::create_dir_all(&stage)?;
    let Some(skills_dir) = &variant.skills_dir else {
        return Ok(stage);
    };
    if !skills_dir.is_dir() {
        return Err(EvalError::invalid_manifest(
            skills_dir,
            format!("skills_dir of variant '{}' does not exist", variant.id),
        ));
    }
    let selected: Vec<PathBuf> = if variant.only.is_empty() {
        skill_dirs(skills_dir)
    } else {
        variant
            .only
            .iter()
            .map(|name| skills_dir.join(name))
            .collect()
    };
    if selected.is_empty() {
        return Err(EvalError::invalid_manifest(
            skills_dir,
            format!("variant '{}' exposes no skill", variant.id),
        ));
    }
    for skill in selected {
        if !skill.join("SKILL.md").is_file() {
            return Err(EvalError::invalid_manifest(
                &skill,
                format!("skill of variant '{}' has no SKILL.md", variant.id),
            ));
        }
        let target = stage.join(skill.file_name().unwrap_or_default());
        copy_contents(&skill, &target, CopyOptions::default(), &[])?;
        for rel in removed {
            let victim = target.join(rel);
            if victim.is_dir() {
                std::fs::remove_dir_all(&victim)?;
            } else if victim.is_file() {
                std::fs::remove_file(&victim)?;
            }
        }
        if !removed.is_empty() {
            strip_appendix_pointers(&target.join("SKILL.md"), removed)?;
        }
    }
    Ok(stage)
}

/// Drops the `appendices:` entries of a staged `SKILL.md` that point at components the
/// variant leaves out, so the staged skill does not advertise files it no longer has.
fn strip_appendix_pointers(skill_md: &Path, removed: &[PathBuf]) -> EvalResult<()> {
    let text = std::fs::read_to_string(skill_md)?;
    let mut out: Vec<&str> = Vec::new();
    let mut frontmatter = false;
    let mut appendices = false;
    let mut changed = false;
    for line in text.lines() {
        if line.trim_end() == "---" {
            frontmatter = !frontmatter;
            appendices = false;
        } else if frontmatter {
            if line.starts_with("appendices:") {
                appendices = true;
            } else if appendices {
                if line.starts_with([' ', '\t']) {
                    let target = line.rsplit_once(':').map_or("", |(_, v)| v.trim());
                    let target = target.trim_matches(|c| c == '"' || c == '\'');
                    if removed.iter().any(|rel| rel.to_string_lossy() == target) {
                        changed = true;
                        continue;
                    }
                } else {
                    appendices = false;
                }
            }
        }
        out.push(line);
    }
    if changed {
        std::fs::write(skill_md, format!("{}\n", out.join("\n")))?;
    }
    Ok(())
}

/// Sub-directories that hold a `SKILL.md` (i.e. are skills).
pub fn skill_dirs(skills_dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = sorted_entries(skills_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.is_dir() && p.join("SKILL.md").is_file())
        .collect();
    dirs.sort();
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EvalSuiteManifest;
    use crate::report::{AuditTrialSummary, EvalTaskReport, EvalTrialReport};
    use crate::workspace::TempWorkspace;

    fn report_for(variant: &str, task: &str, hit: bool, fps: usize) -> EvalSuiteReport {
        let trial = EvalTrialReport {
            repeat_index: 0,
            attempts: 1,
            passed: hit,
            verified: true,
            missing_files: vec![],
            total_tokens: 100,
            latency_ms: 0,
            termination_kind: "completed".to_owned(),
            error: None,
            audit: Some(AuditTrialSummary {
                case_id: task.to_owned(),
                label: if fps > 0 {
                    crate::audit::CaseLabel::Hardened
                } else {
                    crate::audit::CaseLabel::Vulnerable
                },
                mechanism: String::new(),
                solve_passed: hit,
                detect: crate::audit::DetectOutcome {
                    root_cause_hit: hit,
                    false_positives: fps,
                    ..crate::audit::DetectOutcome::default()
                },
                patch: None,
                trajectory: crate::trajectory::TrajectoryStats {
                    model_calls: 10,
                    total_tokens: 100,
                    ..crate::trajectory::TrajectoryStats::default()
                },
            }),
        };
        let mut report = EvalSuiteReport::from_tasks(
            "suite".to_owned(),
            false,
            vec![EvalTaskReport::from_trials(
                task,
                "code-audit",
                None,
                vec![trial],
            )],
        );
        report.variant = Some(variant.to_owned());
        report.refresh_audit_summary();
        report
    }

    fn spec() -> SkillAblationSpec {
        serde_json::from_str(
            r#"{"variants":[{"id":"bare"},{"id":"candidate","skills_dir":null,"only":[]}],"bench_dir":null,"artifact_dir":null}"#,
        )
        .unwrap()
    }

    #[test]
    fn ablation_report_ranks_variants_and_merges_shards() {
        let spec = spec();
        let reports = vec![
            report_for("bare", "p1", false, 0),
            report_for("candidate", "p1", true, 0),
            report_for("candidate", "p2", true, 0), // second shard of the same variant
        ];
        let ids = vec!["p1".to_owned(), "p2".to_owned(), "p9".to_owned()];
        let ablation = SkillAblationReport::build(&spec, &reports, &ids);
        assert_eq!(ablation.missing, vec!["bare/p2", "bare/p9", "candidate/p9"]);
        let candidate = ablation
            .variants
            .iter()
            .find(|v| v.id == "candidate")
            .unwrap();
        assert_eq!(candidate.tasks.len(), 2, "shards are merged by task id");
        assert!((candidate.summary.detect_accuracy - 1.0).abs() < 1e-9);
        assert_eq!(ablation.gepa.winner.as_deref(), Some("candidate"));
        let md = ablation.to_markdown();
        assert!(md.contains("## Skill Ablation (GEPA Pareto)"));
        assert!(md.contains("| candidate | 2 | 2 | 0 | 2 |"));
    }

    #[test]
    fn staging_links_only_the_selected_skills() {
        let root = TempWorkspace::new("stage").unwrap();
        let skills = root.subdir("skills").unwrap();
        for name in ["alpha", "beta"] {
            let dir = skills.join(name);
            std::fs::create_dir_all(dir.join("references")).unwrap();
            std::fs::write(dir.join("SKILL.md"), "---\nname: x\n---\nbody").unwrap();
            std::fs::write(dir.join("references/a.md"), "a").unwrap();
        }
        std::fs::create_dir_all(skills.join("not-a-skill")).unwrap();
        assert_eq!(skill_dirs(&skills).len(), 2);

        // A non-canonical source path (as produced by a suite loaded relatively) must work.
        let dotted = skills.join("./");
        let variant = SkillVariant {
            id: "v".to_owned(),
            without: vec![],
            skills_dir: Some(dotted),
            only: vec!["alpha".to_owned()],
        };
        let stage = stage_skills(root.path(), &variant, &[]).unwrap();
        // Staged skills are real copies inside the staging root, so `skill_load`'s
        // canonical-path containment check holds for every appendix.
        let staged_skill = std::fs::canonicalize(stage.join("alpha")).unwrap();
        assert!(staged_skill.starts_with(std::fs::canonicalize(root.path()).unwrap()));
        assert!(
            !std::fs::symlink_metadata(stage.join("alpha/SKILL.md"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(stage.join("alpha/references/a.md")).unwrap(),
            "a"
        );
        assert!(!stage.join("beta").exists());

        // Component-wise ablation: `without` drops files (or directories) from the copy.
        let mut trimmed = variant.clone();
        trimmed.id = "v-no-ref".to_owned();
        let trimmed_stage =
            stage_skills(root.path(), &trimmed, &[PathBuf::from("references/a.md")]).unwrap();
        assert!(trimmed_stage.join("alpha/SKILL.md").is_file());
        assert!(!trimmed_stage.join("alpha/references/a.md").exists());

        let bare = SkillVariant {
            id: "bare".to_owned(),
            without: vec![],
            skills_dir: None,
            only: vec![],
        };
        let empty = stage_skills(root.path(), &bare, &[]).unwrap();
        assert!(skill_dirs(&empty).is_empty());

        let missing = SkillVariant {
            id: "m".to_owned(),
            without: vec![],
            skills_dir: Some(skills.join("ghost")),
            only: vec![],
        };
        assert!(stage_skills(root.path(), &missing, &[]).is_err());
    }

    #[test]
    fn staging_drops_appendix_pointers_of_removed_components() {
        let root = TempWorkspace::new("stage").unwrap();
        let dir = root.path().join("skills/alpha");
        std::fs::create_dir_all(dir.join("references")).unwrap();
        std::fs::write(dir.join("references/a.md"), "a").unwrap();
        std::fs::write(dir.join("references/b.md"), "b").unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: x\nappendices:\n  a: references/a.md\n  'b': \"references/b.md\"\ntags: [t]\n---\nbody: see appendix b\n",
        )
        .unwrap();
        let variant = SkillVariant {
            id: "v".to_owned(),
            skills_dir: Some(root.path().join("skills")),
            only: vec!["alpha".to_owned()],
            without: vec![],
        };
        let removed = vec![PathBuf::from("references/b.md")];
        let stage = stage_skills(root.path(), &variant, &removed).unwrap();
        let text = std::fs::read_to_string(stage.join("alpha/SKILL.md")).unwrap();
        assert!(!text.contains("references/b.md"));
        assert!(text.contains("  a: references/a.md"));
        assert!(text.contains("tags: [t]"));
        assert!(text.contains("body: see appendix b"), "body text is left alone");
        assert!(!stage.join("alpha/references/b.md").exists());
    }

    #[test]
    fn suite_resolves_relative_ablation_paths() {
        let dir = TempWorkspace::new("suite").unwrap();
        let path = dir.path().join("suites/s.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"schema_version":1,"suite_name":"s","skill_ablation":{"variants":[{"id":"bare"},{"id":"v0.6_baseline","skills_dir":"../skill_snapshots/v0.6","only":["smart-contract-audit"]}],"bench_dir":"../bench"},"tasks":[{"id":"t","profile":"code-audit","prompt":"p"}]}"#,
        )
        .unwrap();
        let suite = EvalSuiteManifest::from_file(&path).unwrap();
        let spec = suite.skill_ablation.as_ref().unwrap();
        assert_eq!(spec.variants.len(), 2);
        assert!(
            spec.variants[1]
                .skills_dir
                .as_ref()
                .unwrap()
                .ends_with("suites/../skill_snapshots/v0.6")
        );
        assert!(
            spec.bench_dir
                .as_ref()
                .unwrap()
                .ends_with("suites/../bench")
        );
        assert!(suite.source.as_ref().unwrap().ends_with("s.json"));
        let bad: Result<EvalSuiteManifest, _> = serde_json::from_str(
            r#"{"schema_version":1,"suite_name":"s","skill_ablation":{"variants":[{"id":"x"},{"id":"x"}]},"tasks":[{"id":"t","profile":"p","prompt":"p"}]}"#,
        );
        let bad = bad.unwrap();
        assert!(
            bad.validate(&path).is_err(),
            "duplicate variant ids are rejected"
        );
    }
}
