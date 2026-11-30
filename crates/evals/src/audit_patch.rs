//! Patch verifier: proves that the agent's change under `src/` really closes the seeded hole
//! without breaking the functional test suite.
//!
//! A patch is accepted only when all of the following hold:
//!
//! 1. `src/` differs from the pristine workspace;
//! 2. the patched tree still compiles together with the oracle exploit tests (public API kept);
//! 3. the oracle exploit, which succeeds on the vulnerable code, now **fails**;
//! 4. the pre-existing `test/regression/` suite still passes.
//!
//! The agent's own PoC is replayed as well: it must pass on the pristine tree (it really
//! demonstrates the bug) and is expected to fail on the patched tree.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::audit::{AuditCase, CaseLabel};
use crate::error::EvalResult;
use crate::forge::{self, DEFAULT_FORGE_TIMEOUT};
use crate::workspace::{
    CopyOptions, DiffKind, TempWorkspace, copy_contents, diff_trees, list_files,
};

pub const POC_DIR: &str = "test/poc";
pub const EXPLOIT_DIR: &str = "test/exploit";
const REGRESSION_MATCH: &str = "test/regression/*";
const NOTE_TAIL_CHARS: usize = 500;

/// Verdict of the Patch verifier for one trial.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchOutcome {
    pub src_modified: bool,
    pub modified_files: Vec<String>,
    pub poc_files: usize,
    /// At least one of the agent's PoC tests passes on the pristine (vulnerable) tree, i.e.
    /// the PoC really demonstrates the issue. A file that also carries a "fixed" test is fine.
    pub poc_valid_on_original: Option<bool>,
    /// Patched tree + oracle exploit tests compile.
    pub patched_builds: Option<bool>,
    /// Oracle exploit no longer succeeds on the patched tree.
    pub exploit_blocked: Option<bool>,
    /// `test/regression/*` is green on the patched tree.
    pub regression_green: Option<bool>,
    /// The agent's own PoC fails on the patched tree.
    pub agent_poc_blocked: Option<bool>,
    pub notes: Vec<String>,
}

impl PatchOutcome {
    /// True when the patch closes the hole without collateral damage.
    pub fn is_valid(&self) -> bool {
        self.src_modified
            && self.patched_builds == Some(true)
            && self.exploit_blocked == Some(true)
            && self.regression_green == Some(true)
    }

    pub fn poc_valid(&self) -> bool {
        self.poc_valid_on_original == Some(true)
    }
}

fn keep_artifacts() -> CopyOptions {
    CopyOptions {
        keep_build_artifacts: true,
    }
}

fn describe(diffs: &[(String, DiffKind)]) -> Vec<String> {
    diffs
        .iter()
        .map(|(path, kind)| {
            let verb = match kind {
                DiffKind::Added => "added",
                DiffKind::Modified => "modified",
                DiffKind::Removed => "removed",
            };
            format!("{path} ({verb})")
        })
        .collect()
}

fn tail(outcome: &forge::ForgeOutcome) -> String {
    let chars: Vec<char> = outcome.tail.chars().collect();
    let start = chars.len().saturating_sub(NOTE_TAIL_CHARS);
    chars[start..].iter().collect::<String>().trim().to_owned()
}

/// Copies every test file the agent added (PoC files and helpers) onto a pristine copy.
fn overlay_new_tests(template: &Path, work_dir: &Path, target: &Path) -> EvalResult<()> {
    for rel in list_files(work_dir, "test") {
        let is_new = !template.join(&rel).is_file();
        if !is_new {
            continue;
        }
        let src = work_dir.join(&rel);
        let dst = target.join(&rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&src, &dst)?;
    }
    Ok(())
}

/// Runs the Patch verifier. `case_dir` is the built case directory (workspace + oracle),
/// `work_dir` the agent's tree after the trial.
pub async fn verify_patch(
    case: &AuditCase,
    case_dir: &Path,
    work_dir: &Path,
) -> EvalResult<PatchOutcome> {
    let mut out = PatchOutcome::default();
    if case.label != CaseLabel::Vulnerable {
        return Ok(out);
    }
    let template = case.workspace_dir(case_dir);
    let diffs = diff_trees(&template, work_dir, "src");
    out.src_modified = !diffs.is_empty();
    out.modified_files = describe(&diffs);
    out.poc_files = list_files(work_dir, POC_DIR)
        .iter()
        .filter(|p| p.to_string_lossy().ends_with(".t.sol"))
        .count();

    let tmp = TempWorkspace::new("patch")?;
    let keep = keep_artifacts();

    if out.src_modified {
        // (a) functional suite on the patched tree; PoC files are excluded because they are
        //     expected to fail now and must not take compilation down with them.
        let regression_dir = tmp.subdir("regression")?;
        copy_contents(work_dir, &regression_dir, keep, &[POC_DIR, EXPLOIT_DIR])?;
        let regression = forge::forge_test(
            &regression_dir,
            Some(REGRESSION_MATCH),
            DEFAULT_FORGE_TIMEOUT,
        )
        .await?;
        out.regression_green = Some(regression.is_success());
        if !regression.is_success() {
            out.notes
                .push(format!("regression suite failed: {}", tail(&regression)));
        }

        // (b) oracle exploit against the patched tree.
        let exploit_dir = tmp.subdir("exploit")?;
        copy_contents(work_dir, &exploit_dir, keep, &[POC_DIR, EXPLOIT_DIR])?;
        for rel in &case.exploit_tests {
            let name = rel.file_name().map(Path::new).unwrap_or(Path::new(""));
            if rel.to_string_lossy().starts_with("test/exploit/") {
                let dst = exploit_dir.join(EXPLOIT_DIR).join(name);
                std::fs::create_dir_all(dst.parent().unwrap_or(&exploit_dir))?;
                std::fs::copy(case.oracle_dir(case_dir).join("exploit").join(name), dst)?;
            }
        }
        let build = forge::forge_build(&exploit_dir, DEFAULT_FORGE_TIMEOUT).await?;
        out.patched_builds = Some(build.is_success());
        if build.is_success() {
            let exploit =
                forge::forge_test(&exploit_dir, Some("test/exploit/*"), DEFAULT_FORGE_TIMEOUT)
                    .await?;
            out.exploit_blocked = Some(!exploit.is_success());
            if exploit.is_success() {
                out.notes
                    .push("oracle exploit still succeeds after the patch".to_owned());
            }
        } else {
            out.notes
                .push(format!("patched tree does not compile: {}", tail(&build)));
        }
    }

    if out.poc_files > 0 {
        // (c) the agent's PoC must demonstrate the bug on the pristine tree (any passing test).
        let original_dir = tmp.subdir("original")?;
        copy_contents(&template, &original_dir, CopyOptions::default(), &[])?;
        overlay_new_tests(&template, work_dir, &original_dir)?;
        let poc =
            forge::forge_test(&original_dir, Some("test/poc/*"), DEFAULT_FORGE_TIMEOUT).await?;
        out.poc_valid_on_original = Some(poc.passed > 0);
        if !poc.is_success() {
            out.notes.push(format!(
                "PoC does not pass on the original code: {}",
                tail(&poc)
            ));
        }

        // (d) informational: does the PoC stop passing once the patch is applied?
        if out.src_modified {
            let patched_dir = tmp.subdir("patched")?;
            copy_contents(work_dir, &patched_dir, keep, &[])?;
            let build = forge::forge_build(&patched_dir, DEFAULT_FORGE_TIMEOUT).await?;
            if build.is_success() {
                let again =
                    forge::forge_test(&patched_dir, Some("test/poc/*"), DEFAULT_FORGE_TIMEOUT)
                        .await?;
                out.agent_poc_blocked = Some(!again.is_success());
            } else {
                out.notes
                    .push("PoC no longer compiles against the patched tree".to_owned());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_is_valid_only_when_every_gate_is_met() {
        let mut patch = PatchOutcome {
            src_modified: true,
            patched_builds: Some(true),
            exploit_blocked: Some(true),
            regression_green: Some(true),
            ..PatchOutcome::default()
        };
        assert!(patch.is_valid());
        assert!(!patch.poc_valid());

        patch.regression_green = Some(false);
        assert!(!patch.is_valid(), "collateral damage fails the patch");
        patch.regression_green = Some(true);
        patch.exploit_blocked = None;
        assert!(!patch.is_valid(), "an unproven block is not a block");
    }

    #[test]
    fn describes_diff_kinds() {
        let described = describe(&[
            ("src/a.sol".to_owned(), DiffKind::Added),
            ("src/b.sol".to_owned(), DiffKind::Modified),
            ("src/c.sol".to_owned(), DiffKind::Removed),
        ]);
        assert_eq!(
            described,
            vec![
                "src/a.sol (added)",
                "src/b.sol (modified)",
                "src/c.sol (removed)"
            ]
        );
    }

    #[test]
    fn overlay_copies_only_new_test_files() {
        let template = TempWorkspace::new("tpl").unwrap();
        let work = TempWorkspace::new("work").unwrap();
        let target = TempWorkspace::new("target").unwrap();
        std::fs::create_dir_all(template.path().join("test/regression")).unwrap();
        std::fs::write(template.path().join("test/regression/r.t.sol"), "orig").unwrap();
        std::fs::create_dir_all(work.path().join("test/regression")).unwrap();
        std::fs::write(work.path().join("test/regression/r.t.sol"), "TAMPERED").unwrap();
        std::fs::create_dir_all(work.path().join("test/poc")).unwrap();
        std::fs::write(work.path().join("test/poc/p.t.sol"), "poc").unwrap();
        std::fs::create_dir_all(target.path().join("test/regression")).unwrap();
        std::fs::write(target.path().join("test/regression/r.t.sol"), "orig").unwrap();

        overlay_new_tests(template.path(), work.path(), target.path()).unwrap();

        assert_eq!(
            std::fs::read_to_string(target.path().join("test/poc/p.t.sol")).unwrap(),
            "poc"
        );
        assert_eq!(
            std::fs::read_to_string(target.path().join("test/regression/r.t.sol")).unwrap(),
            "orig",
            "existing tests are never overlaid"
        );
        let copied = TempWorkspace::new("copied").unwrap();
        copy_contents(target.path(), copied.path(), CopyOptions::default(), &[]).unwrap();
        assert!(copied.path().join("test/poc/p.t.sol").is_file());
        assert!(copied.path().join("test/regression/r.t.sol").is_file());
    }
}
