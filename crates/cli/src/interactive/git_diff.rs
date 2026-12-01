//! Workspace `git diff` collector for Codex-style `/diff` and `/review` commands.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};

/// Structured workspace git diff payload rendered as rich `FileDiffBlock`s in
/// the TUI or compact unified diff text in `--ui plain`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceDiffReport {
    /// Human-readable scope description (e.g. `working tree vs HEAD`, `staged`, `vs main`).
    pub scope_label: String,
    /// Raw unified diff text (fed into `parse_unified_diff_blocks`).
    pub raw_diff: String,
    /// Untracked non-ignored files discovered via `git ls-files --others --exclude-standard`.
    pub untracked_files: Vec<String>,
    /// Compact `git diff --stat` summary when available.
    pub stat_summary: String,
}

impl WorkspaceDiffReport {
    pub fn is_empty(&self) -> bool {
        self.raw_diff.trim().is_empty() && self.untracked_files.is_empty()
    }
}

/// Target mode parsed from `/diff [args]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffTarget {
    /// Uncommitted changes (staged + unstaged vs `HEAD`, plus untracked files).
    Uncommitted,
    /// Staged changes only (`--staged` / `--cached`).
    Staged,
    /// Changes relative to a specific git ref (`main`, `HEAD~1`, commit SHA, etc.).
    BaseRef(String),
}

/// Parses optional `/diff` arguments into a [`DiffTarget`].
pub fn parse_diff_target(raw: Option<&str>) -> DiffTarget {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DiffTarget::Uncommitted;
    };
    match s {
        "--staged" | "--cached" | "staged" | "cached" => DiffTarget::Staged,
        other => DiffTarget::BaseRef(other.to_owned()),
    }
}

fn run_git(workdir: &Path, args: &[&str]) -> Result<std::process::Output> {
    let out = Command::new("git")
        .args(args)
        .current_dir(workdir)
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run git {}: {e}", args.join(" ")))?;
    Ok(out)
}

fn is_git_repo(workdir: &Path) -> bool {
    run_git(workdir, &["rev-parse", "--is-inside-work-tree"])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn has_head_commit(workdir: &Path) -> bool {
    run_git(workdir, &["rev-parse", "--verify", "HEAD"])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Collects a [`WorkspaceDiffReport`] from `workdir` for the requested scope.
pub fn collect_workspace_diff(
    workdir: &Path,
    raw_args: Option<&str>,
) -> Result<WorkspaceDiffReport> {
    if !is_git_repo(workdir) {
        bail!("not inside a git repository ({})", workdir.display());
    }

    let target = parse_diff_target(raw_args);
    let (scope_label, diff_args, stat_args, include_untracked): (String, Vec<String>, Vec<String>, bool) =
        match target {
            DiffTarget::Staged => (
                "staged changes".to_owned(),
                vec!["diff".into(), "--no-color".into(), "--cached".into()],
                vec!["diff".into(), "--no-color".into(), "--cached".into(), "--stat".into()],
                false,
            ),
            DiffTarget::BaseRef(ref base) => (
                format!("diff vs {base}"),
                vec!["diff".into(), "--no-color".into(), base.clone()],
                vec!["diff".into(), "--no-color".into(), "--stat".into(), base.clone()],
                false,
            ),
            DiffTarget::Uncommitted => {
                if has_head_commit(workdir) {
                    (
                        "working tree vs HEAD".to_owned(),
                        vec!["diff".into(), "--no-color".into(), "HEAD".into()],
                        vec!["diff".into(), "--no-color".into(), "--stat".into(), "HEAD".into()],
                        true,
                    )
                } else {
                    (
                        "working tree (unborn HEAD)".to_owned(),
                        vec!["diff".into(), "--no-color".into()],
                        vec!["diff".into(), "--no-color".into(), "--stat".into()],
                        true,
                    )
                }
            }
        };

    let diff_refs: Vec<&str> = diff_args.iter().map(String::as_str).collect();
    let diff_out = run_git(workdir, &diff_refs)?;
    if !diff_out.status.success() {
        let stderr = String::from_utf8_lossy(&diff_out.stderr).trim().to_owned();
        bail!("git {} failed: {stderr}", diff_args.join(" "));
    }
    let mut raw_diff = String::from_utf8_lossy(&diff_out.stdout).into_owned();

    // For unborn HEAD, also include staged changes if any exist.
    if matches!(parse_diff_target(raw_args), DiffTarget::Uncommitted)
        && !has_head_commit(workdir)
        && let Ok(staged) = run_git(workdir, &["diff", "--no-color", "--cached"])
        && staged.status.success()
    {
        let staged_txt = String::from_utf8_lossy(&staged.stdout);
        if !staged_txt.trim().is_empty() {
            if !raw_diff.is_empty() && !raw_diff.ends_with('\n') {
                raw_diff.push('\n');
            }
            raw_diff.push_str(&staged_txt);
        }
    }

    let stat_refs: Vec<&str> = stat_args.iter().map(String::as_str).collect();
    let stat_summary = run_git(workdir, &stat_refs)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();

    let mut untracked_files = Vec::new();
    if include_untracked
        && let Ok(ls) = run_git(workdir, &["ls-files", "--others", "--exclude-standard"])
        && ls.status.success()
    {
        for line in String::from_utf8_lossy(&ls.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                untracked_files.push(trimmed.to_owned());
            }
        }
    }

    Ok(WorkspaceDiffReport {
        scope_label,
        raw_diff,
        untracked_files,
        stat_summary,
    })
}

/// Formats a [`WorkspaceDiffReport`] as readable plain text (used by `--ui plain`).
pub fn format_diff_report_plain(report: &WorkspaceDiffReport) -> String {
    if report.is_empty() {
        return format!("No changes ({}).", report.scope_label);
    }
    let mut out = format!("Git diff ({}):\n", report.scope_label);
    if !report.stat_summary.is_empty() {
        let _ = writeln!(out, "{}\n", report.stat_summary);
    }
    if !report.raw_diff.trim().is_empty() {
        out.push_str(report.raw_diff.trim_end());
        out.push('\n');
    }
    if !report.untracked_files.is_empty() {
        let _ = writeln!(out, "\nUntracked files ({}):", report.untracked_files.len());
        for f in report.untracked_files.iter().take(25) {
            let _ = writeln!(out, "  ? {f}");
        }
        if report.untracked_files.len() > 25 {
            let _ = writeln!(out, "  … +{} more", report.untracked_files.len() - 25);
        }
    }
    out.trim_end().to_owned()
}

/// Builds a concise header/untracked summary line for TUI display alongside
/// structured `SemanticBlock::FileDiffBlock` cards.
pub fn format_diff_summary_notice(report: &WorkspaceDiffReport) -> String {
    if report.is_empty() {
        return format!("Working tree clean — no changes ({}).", report.scope_label);
    }
    let mut parts = vec![format!("git diff ({})", report.scope_label)];
    if !report.untracked_files.is_empty() {
        let preview: Vec<&str> = report
            .untracked_files
            .iter()
            .take(5)
            .map(String::as_str)
            .collect();
        let more = report.untracked_files.len().saturating_sub(preview.len());
        let suffix = if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        };
        parts.push(format!(
            "untracked ({}): {}{suffix}",
            report.untracked_files.len(),
            preview.join(", ")
        ));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_core::semantic_blocks::parse_unified_diff_blocks;

    fn init_temp_repo(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qioqio_diff_test_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "test@qioqio.local"]);
        run(&["config", "user.name", "Qioqio Test"]);
        std::fs::write(dir.join("hello.txt"), "line1\nline2\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "init"]);
        dir
    }

    #[test]
    fn collects_uncommitted_staged_and_untracked_diffs() {
        let dir = init_temp_repo("basic");
        // Clean tree first.
        let clean = collect_workspace_diff(&dir, None).unwrap();
        assert!(clean.is_empty());

        // Modify tracked file + add untracked file.
        std::fs::write(dir.join("hello.txt"), "line1\nline2_mod\nline3\n").unwrap();
        std::fs::write(dir.join("new_file.txt"), "brand new\n").unwrap();

        let report = collect_workspace_diff(&dir, None).unwrap();
        assert!(!report.is_empty());
        assert_eq!(report.untracked_files, vec!["new_file.txt".to_owned()]);
        let blocks = parse_unified_diff_blocks(&report.raw_diff);
        assert_eq!(blocks.len(), 1);
        assert!(format_diff_report_plain(&report).contains("line2_mod"));
        assert!(format_diff_summary_notice(&report).contains("new_file.txt"));

        // Stage change and check `--staged`.
        let st = Command::new("git")
            .args(["add", "hello.txt"])
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(st.success());
        let staged = collect_workspace_diff(&dir, Some("--staged")).unwrap();
        assert!(!staged.raw_diff.is_empty());
        assert!(staged.untracked_files.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
