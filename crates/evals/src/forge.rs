//! Thin async wrapper around `forge build` / `forge test` used by the patch verifier.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{EvalError, EvalResult};

/// Generous default: compiling the dependency tree from a cold cache takes ~20 s per project.
pub const DEFAULT_FORGE_TIMEOUT: Duration = Duration::from_secs(1200);

/// Result of one forge invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeOutcome {
    /// Process exit code; `None` when the run timed out or forge could not be spawned.
    pub exit_code: Option<i32>,
    pub passed: usize,
    pub failed: usize,
    pub timed_out: bool,
    /// Last lines of combined output, for diagnostics.
    pub tail: String,
}

impl ForgeOutcome {
    pub fn is_success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

async fn run_forge(args: &[&str], cwd: &Path, timeout: Duration) -> EvalResult<ForgeOutcome> {
    let mut cmd = tokio::process::Command::new("forge");
    cmd.args(args)
        .current_dir(cwd)
        .env("FOUNDRY_DISABLE_NIGHTLY_WARNING", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = cmd.spawn().map_err(|err| {
        EvalError::Execution(format!("cannot spawn `forge` (is Foundry on PATH?): {err}"))
    })?;
    let joined = tokio::time::timeout(timeout, child.wait_with_output()).await;
    let output = match joined {
        Ok(res) => res.map_err(EvalError::Io)?,
        Err(_) => {
            return Ok(ForgeOutcome {
                timed_out: true,
                tail: format!(
                    "forge {} timed out after {}s",
                    args.join(" "),
                    timeout.as_secs()
                ),
                ..ForgeOutcome::default()
            });
        }
    };
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let (passed, failed) = parse_test_counts(&text);
    Ok(ForgeOutcome {
        exit_code: output.status.code(),
        passed,
        failed,
        timed_out: false,
        tail: tail_of(&text, 4000),
    })
}

/// Captures the `<n> tests passed, <m> failed` summary line forge prints at the end.
fn parse_test_counts(text: &str) -> (usize, usize) {
    let mut passed = 0;
    let mut failed = 0;
    for line in text.lines().rev() {
        let Some((head, rest)) = line.split_once(" tests passed, ") else {
            continue;
        };
        let Some(count) = head.trim().rsplit(' ').next() else {
            continue;
        };
        let Ok(p) = count.parse::<usize>() else {
            continue;
        };
        let Some((f, _)) = rest.split_once(" failed") else {
            continue;
        };
        let Ok(f) = f.trim().parse::<usize>() else {
            continue;
        };
        passed = p;
        failed = f;
        break;
    }
    (passed, failed)
}

fn tail_of(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let start = text
        .char_indices()
        .rev()
        .nth(max_chars - 1)
        .map_or(0, |(i, _)| i);
    text[start..].to_owned()
}

/// `forge build` in `cwd`.
pub async fn forge_build(cwd: &Path, timeout: Duration) -> EvalResult<ForgeOutcome> {
    run_forge(&["build"], cwd, timeout).await
}

/// `forge test [--match-path <pattern>]` in `cwd`.
pub async fn forge_test(
    cwd: &Path,
    match_path: Option<&str>,
    timeout: Duration,
) -> EvalResult<ForgeOutcome> {
    let mut args: Vec<&str> = vec!["test"];
    if let Some(pattern) = match_path {
        args.extend(["--match-path", pattern]);
    }
    run_forge(&args, cwd, timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_forge_summary_line() {
        assert_eq!(
            parse_test_counts(
                "[PASS] test_A() (gas: 1)\nSuite result: ok. 2 passed; 0 failed\n\nRan 2 test suites: 3 tests passed, 1 failed, 0 skipped (4 total tests)\n"
            ),
            (3, 1)
        );
        assert_eq!(
            parse_test_counts("No files changed, compilation skipped"),
            (0, 0)
        );
    }

    #[test]
    fn tail_keeps_last_characters() {
        let text = "abcdef";
        assert_eq!(tail_of(text, 3), "def");
        assert_eq!(tail_of(text, 10), "abcdef");
    }

    #[tokio::test]
    async fn missing_forge_binary_is_a_reported_error_not_a_panic() {
        let dir = std::env::temp_dir().join(format!("qioqio-forge-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let outcome = forge_build(&dir, Duration::from_secs(5)).await;
        let _ = std::fs::remove_dir_all(&dir);
        if which_forge().is_some() {
            return; // forge installed: building an empty dir is a legitimate success/failure
        }
        assert!(outcome.is_err());
    }

    fn which_forge() -> Option<std::path::PathBuf> {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|p| p.join("forge"))
                .find(|p| p.is_file())
        })
    }
}
