//! Codex-style code review prompt & diff collector powering both interactive
//! `/review` and top-level `qioqio-harness review`.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};

use crate::interactive::git_diff::collect_workspace_diff;

/// Maximum raw diff bytes embedded directly into the review prompt so huge
/// changes never overflow context (the agent can `read` any file on demand).
const MAX_EMBEDDED_DIFF_BYTES: usize = 48 * 1024;

/// Target scope for a code review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewTarget {
    /// Review uncommitted working tree changes vs `HEAD` (+ untracked files).
    Uncommitted,
    /// Review changes relative to a base branch or git ref (`git diff <base>`).
    BaseRef(String),
    /// Review a specific commit (`git show <sha>`).
    Commit(String),
}

/// Parsed review specification shared by `/review` and `qioqio-harness review`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRequest {
    pub target: ReviewTarget,
    pub custom_instructions: Option<String>,
}

/// Prepared review prompt ready for agent execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltReviewPrompt {
    pub banner: String,
    pub prompt: String,
    pub scope_label: String,
}

/// Parses interactive `/review [base <ref> | commit <sha> | <instructions>]`.
pub fn parse_interactive_review_args(raw: Option<&str>) -> ReviewRequest {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return ReviewRequest {
            target: ReviewTarget::Uncommitted,
            custom_instructions: None,
        };
    };
    let mut parts = trimmed.split_whitespace();
    let first = parts.next().unwrap_or_default();
    if matches!(first, "base" | "--base")
        && let Some(ref_name) = parts.next()
    {
        let rest: String = parts.collect::<Vec<_>>().join(" ");
        return ReviewRequest {
            target: ReviewTarget::BaseRef(ref_name.to_owned()),
            custom_instructions: (!rest.is_empty()).then_some(rest),
        };
    }
    if matches!(first, "commit" | "--commit")
        && let Some(sha) = parts.next()
    {
        let rest: String = parts.collect::<Vec<_>>().join(" ");
        return ReviewRequest {
            target: ReviewTarget::Commit(sha.to_owned()),
            custom_instructions: (!rest.is_empty()).then_some(rest),
        };
    }
    if matches!(first, "--uncommitted" | "uncommitted") {
        let rest: String = parts.collect::<Vec<_>>().join(" ");
        return ReviewRequest {
            target: ReviewTarget::Uncommitted,
            custom_instructions: (!rest.is_empty()).then_some(rest),
        };
    }
    ReviewRequest {
        target: ReviewTarget::Uncommitted,
        custom_instructions: Some(trimmed.to_owned()),
    }
}

fn collect_commit_diff(workdir: &Path, sha: &str) -> Result<(String, String)> {
    let out = Command::new("git")
        .args(["show", "--no-color", "--stat", "--patch", sha])
        .current_dir(workdir)
        .output()
        .map_err(|e| anyhow::anyhow!("failed to run git show {sha}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        bail!("git show {sha} failed: {stderr}");
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.trim().is_empty() {
        bail!("commit '{sha}' produced an empty diff");
    }
    Ok((format!("commit {sha}"), text))
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

/// Collects diff material from `workdir` and builds a structured Codex-style
/// prioritized (`[P0]`-`[P3]`) code review prompt.
pub fn build_review_prompt(workdir: &Path, req: &ReviewRequest) -> Result<BuiltReviewPrompt> {
    let (scope_label, raw_diff, stat_summary, untracked) = match &req.target {
        ReviewTarget::Uncommitted => {
            let report = collect_workspace_diff(workdir, None)?;
            if report.is_empty() && req.custom_instructions.is_none() {
                bail!("nothing to review: working tree is clean (use `/review base <ref>` or `/review commit <sha>`)");
            }
            (
                report.scope_label,
                report.raw_diff,
                report.stat_summary,
                report.untracked_files,
            )
        }
        ReviewTarget::BaseRef(base) => {
            let report = collect_workspace_diff(workdir, Some(base))?;
            if report.is_empty() && req.custom_instructions.is_none() {
                bail!("nothing to review: no diff against '{base}'");
            }
            (
                report.scope_label,
                report.raw_diff,
                report.stat_summary,
                report.untracked_files,
            )
        }
        ReviewTarget::Commit(sha) => {
            let (label, patch) = collect_commit_diff(workdir, sha)?;
            (label, patch, String::new(), Vec::new())
        }
    };

    let (embedded_diff, truncated) = truncate_utf8_bytes(&raw_diff, MAX_EMBEDDED_DIFF_BYTES);
    let mut prompt = String::new();
    let _ = writeln!(
        prompt,
        "Perform a thorough, prioritized code review for: {scope_label}."
    );
    let _ = writeln!(prompt);
    let _ = writeln!(prompt, "## Review Guidelines");
    let _ = writeln!(
        prompt,
        "- Focus on correctness bugs, security/safety flaws, race conditions, regressions, edge-case panics, and missing tests."
    );
    let _ = writeln!(
        prompt,
        "- Classify every finding by severity: `[P0]` Critical, `[P1]` High, `[P2]` Medium, `[P3]` Low."
    );
    let _ = writeln!(
        prompt,
        "- Cite exact `file:line`, explain the failure mode concisely, and propose a concrete fix."
    );
    let _ = writeln!(
        prompt,
        "- Do NOT edit files during review; inspect surrounding context with read-only tools if needed."
    );
    let _ = writeln!(
        prompt,
        "- End with a clear verdict (`Approve`, `Approve with nits`, or `Request Changes`)."
    );

    if let Some(custom) = req.custom_instructions.as_deref() {
        let _ = writeln!(prompt, "\n## Additional Review Focus\n{custom}");
    }
    if !stat_summary.is_empty() {
        let _ = writeln!(prompt, "\n## Diff Stat\n```text\n{stat_summary}\n```");
    }
    if !untracked.is_empty() {
        let _ = writeln!(prompt, "\n## Untracked Files ({})", untracked.len());
        for f in untracked.iter().take(30) {
            let _ = writeln!(prompt, "- `{f}`");
        }
    }
    if !embedded_diff.trim().is_empty() {
        let _ = writeln!(prompt, "\n## Diff\n```diff\n{}\n```", embedded_diff.trim_end());
        if truncated {
            let _ = writeln!(
                prompt,
                "\n*(Diff truncated at {MAX_EMBEDDED_DIFF_BYTES} bytes; use read/search tools to inspect remaining files.)*"
            );
        }
    }

    let banner = format!("🔍 Starting code review ({scope_label})…");
    Ok(BuiltReviewPrompt {
        banner,
        prompt,
        scope_label,
    })
}

/// Fast local heuristic scan over added (`+`) diff lines for obvious hardcoded
/// secrets (API keys, private keys, tokens) surfaced upfront in `/security-review`.
pub fn scan_diff_for_secrets(raw_diff: &str) -> Vec<String> {
    let patterns: &[(&str, &str)] = &[
        ("PRIVATE KEY-----", "PEM private key material"),
        ("sk-ant-", "Anthropic API key prefix"),
        ("AKIA", "AWS access key ID prefix"),
        ("ghp_", "GitHub personal access token"),
        ("github_pat_", "GitHub fine-grained PAT"),
        ("xoxb-", "Slack bot token"),
    ];
    let mut findings = Vec::new();
    let mut current_file = String::from("<diff>");
    for line in raw_diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            current_file = rest.trim().to_owned();
            continue;
        }
        if !line.starts_with('+') || line.starts_with("+++") {
            continue;
        }
        for (needle, label) in patterns {
            if line.contains(needle) {
                findings.push(format!("{current_file}: possible {label} detected"));
            }
        }
        if line.contains("sk-")
            && !line.contains("sk-ant-")
            && line
                .split("sk-")
                .skip(1)
                .any(|tail| tail.chars().take_while(char::is_ascii_alphanumeric).count() >= 20)
        {
            findings.push(format!("{current_file}: possible API secret key (`sk-...`) detected"));
        }
    }
    findings.sort();
    findings.dedup();
    findings
}

/// Collects diff material and builds a Claude Code-style `/security-review`
/// prompt focused on vulnerabilities, secret leaks, and exploitability.
pub fn build_security_review_prompt(workdir: &Path, req: &ReviewRequest) -> Result<BuiltReviewPrompt> {
    let base = build_review_prompt(workdir, req)?;
    let raw_diff = match &req.target {
        ReviewTarget::Uncommitted => collect_workspace_diff(workdir, None)?.raw_diff,
        ReviewTarget::BaseRef(b) => collect_workspace_diff(workdir, Some(b))?.raw_diff,
        ReviewTarget::Commit(sha) => collect_commit_diff(workdir, sha)?.1,
    };
    let secret_hits = scan_diff_for_secrets(&raw_diff);
    let mut prompt = String::new();
    let _ = writeln!(
        prompt,
        "Perform a focused SECURITY REVIEW of pending changes ({}).",
        base.scope_label
    );
    let _ = writeln!(prompt, "\n## Security Checklist");
    let _ = writeln!(
        prompt,
        "- Injection (SQL, command/shell, template, XSS, LDAP), SSRF, path traversal, unsafe deserialization."
    );
    let _ = writeln!(
        prompt,
        "- Authentication / authorization bypasses, missing permission checks, privilege escalation, IDOR."
    );
    let _ = writeln!(
        prompt,
        "- Hardcoded secrets, credential/token leaks into logs/events, weak crypto or predictable randomness."
    );
    let _ = writeln!(
        prompt,
        "- Concurrency/TOCTOU races, resource exhaustion/DoS, unsafe memory/FFI or unchecked panic paths."
    );
    let _ = writeln!(
        prompt,
        "- Classify findings by `[CRITICAL]`, `[HIGH]`, `[MEDIUM]`, `[LOW]` with `file:line`, attack vector, and concrete remediation. Do NOT edit files."
    );
    if !secret_hits.is_empty() {
        let _ = writeln!(prompt, "\n## Local Secret Pre-Scan Alerts ({})", secret_hits.len());
        for hit in &secret_hits {
            let _ = writeln!(prompt, "- ⚠ {hit}");
        }
    }
    let _ = writeln!(prompt, "\n---\n{}", base.prompt);

    let banner = if secret_hits.is_empty() {
        format!("🛡 Starting security review ({}) — local secret pre-scan clean…", base.scope_label)
    } else {
        format!(
            "🛡 Starting security review ({}) — ⚠ {} local secret pre-scan alert(s)!",
            base.scope_label,
            secret_hits.len()
        )
    };
    Ok(BuiltReviewPrompt {
        banner,
        prompt,
        scope_label: base.scope_label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_interactive_review_targets_and_instructions() {
        assert_eq!(
            parse_interactive_review_args(None),
            ReviewRequest {
                target: ReviewTarget::Uncommitted,
                custom_instructions: None,
            }
        );
        assert_eq!(
            parse_interactive_review_args(Some("base main check locking")),
            ReviewRequest {
                target: ReviewTarget::BaseRef("main".to_owned()),
                custom_instructions: Some("check locking".to_owned()),
            }
        );
        assert_eq!(
            parse_interactive_review_args(Some("commit abc1234")),
            ReviewRequest {
                target: ReviewTarget::Commit("abc1234".to_owned()),
                custom_instructions: None,
            }
        );
        assert_eq!(
            parse_interactive_review_args(Some("focus on SQL injection")),
            ReviewRequest {
                target: ReviewTarget::Uncommitted,
                custom_instructions: Some("focus on SQL injection".to_owned()),
            }
        );
    }

    #[test]
    fn builds_review_prompt_for_uncommitted_and_commit_diffs() {
        let dir = std::env::temp_dir().join(format!("qioqio_review_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@qioqio.local"]);
        git(&["config", "user.name", "Qioqio Test"]);
        std::fs::write(dir.join("lib.rs"), "pub fn add(a: i32, b: i32) -> i32 { a + b }\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "initial"]);

        // Clean working tree errors with helpful guidance.
        assert!(build_review_prompt(&dir, &parse_interactive_review_args(None)).is_err());

        // Commit review succeeds on HEAD.
        let commit_rev = build_review_prompt(&dir, &parse_interactive_review_args(Some("commit HEAD")))
            .expect("commit review");
        assert!(commit_rev.prompt.contains("[P0]"));
        assert!(commit_rev.prompt.contains("pub fn add"));

        // Uncommitted modification succeeds with custom focus.
        std::fs::write(dir.join("lib.rs"), "pub fn add(a: i32, b: i32) -> i32 { a - b }\n").unwrap();
        let uncomm = build_review_prompt(&dir, &parse_interactive_review_args(Some("check arithmetic")))
            .expect("uncommitted review");
        assert!(uncomm.prompt.contains("check arithmetic"));
        assert!(uncomm.prompt.contains("a - b"));

        let hits = scan_diff_for_secrets(
            "+++ b/src/auth.rs\n+const KEY: &str = \"ghp_1234567890abcdef1234567890\";\n+const PEM: &str = \"-----BEGIN RSA PRIVATE KEY-----\";\n",
        );
        assert_eq!(hits.len(), 2, "expected 2 secret alerts: {hits:?}");

        let sec = build_security_review_prompt(&dir, &parse_interactive_review_args(None))
            .expect("security review");
        assert!(sec.prompt.contains("SECURITY REVIEW"));
        assert!(sec.banner.contains("security review"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
