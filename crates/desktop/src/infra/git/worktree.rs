//! Structured Git worktree discovery, canonical path calculation, and branch creation helpers.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Structured metadata for a single entry reported by `git worktree list --porcelain`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitWorktreeInfo {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head_sha: String,
    pub is_main: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    pub prunable: bool,
}

/// Parses `git worktree list --porcelain` output into [`GitWorktreeInfo`] records.
///
/// The first non-bare entry is always marked `is_main = true`, matching Git's porcelain contract.
#[must_use]
pub fn parse_worktree_list_porcelain(raw: &str) -> Vec<GitWorktreeInfo> {
    let mut out = Vec::new();
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_branch: Option<String> = None;
    let mut cur_head = String::new();
    let mut cur_detached = false;
    let mut cur_locked = false;
    let mut cur_prunable = false;
    let mut cur_bare = false;

    let flush = |out: &mut Vec<GitWorktreeInfo>,
                 cur_path: &mut Option<PathBuf>,
                 cur_branch: &mut Option<String>,
                 cur_head: &mut String,
                 cur_detached: &mut bool,
                 cur_locked: &mut bool,
                 cur_prunable: &mut bool,
                 cur_bare: &mut bool| {
        if let Some(path) = cur_path.take()
            && !*cur_bare
        {
            let is_main = out.is_empty();
            out.push(GitWorktreeInfo {
                path,
                branch: cur_branch.take(),
                head_sha: std::mem::take(cur_head),
                is_main,
                is_detached: *cur_detached,
                is_locked: *cur_locked,
                prunable: *cur_prunable,
            });
        } else {
            cur_branch.take();
            cur_head.clear();
        }
        *cur_detached = false;
        *cur_locked = false;
        *cur_prunable = false;
        *cur_bare = false;
    };

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            flush(
                &mut out,
                &mut cur_path,
                &mut cur_branch,
                &mut cur_head,
                &mut cur_detached,
                &mut cur_locked,
                &mut cur_prunable,
                &mut cur_bare,
            );
            continue;
        }
        if let Some(path_str) = line.strip_prefix("worktree ") {
            if cur_path.is_some() {
                flush(
                    &mut out,
                    &mut cur_path,
                    &mut cur_branch,
                    &mut cur_head,
                    &mut cur_detached,
                    &mut cur_locked,
                    &mut cur_prunable,
                    &mut cur_bare,
                );
            }
            cur_path = Some(PathBuf::from(path_str.trim()));
        } else if let Some(sha) = line.strip_prefix("HEAD ") {
            cur_head = sha.trim().to_string();
        } else if let Some(refname) = line.strip_prefix("branch ") {
            let trimmed = refname.trim();
            let short = trimmed.strip_prefix("refs/heads/").unwrap_or(trimmed);
            if !short.is_empty() {
                cur_branch = Some(short.to_string());
            }
        } else if line == "detached" {
            cur_detached = true;
        } else if line == "bare" {
            cur_bare = true;
        } else if line == "locked" || line.starts_with("locked ") {
            cur_locked = true;
        } else if line == "prunable" || line.starts_with("prunable ") {
            cur_prunable = true;
        }
    }

    flush(
        &mut out,
        &mut cur_path,
        &mut cur_branch,
        &mut cur_head,
        &mut cur_detached,
        &mut cur_locked,
        &mut cur_prunable,
        &mut cur_bare,
    );
    out
}

/// Lists all Git worktrees (main + linked) associated with the repository containing `dir`.
#[must_use]
pub fn git_list_worktrees(dir: &Path) -> Vec<GitWorktreeInfo> {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["worktree", "list", "--porcelain"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_worktree_list_porcelain(&String::from_utf8_lossy(&out.stdout))
}

/// Returns the main worktree root directory for any directory inside a Git repo (or linked worktree).
#[must_use]
pub fn git_main_worktree_root(dir: &Path) -> Option<PathBuf> {
    let worktrees = git_list_worktrees(dir);
    if let Some(main) = worktrees.into_iter().find(|wt| wt.is_main) {
        return Some(main.path);
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// Sanitizes an arbitrary repo or branch name into a filesystem-safe single path segment.
#[must_use]
pub fn sanitize_path_slug(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
            out.push(c);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Computes the canonical external worktree path:
/// `<root>/<repo_slug>/<branch_slug>` (e.g. `~/.qioqio/worktrees/qioqio-harness/qioqio-feat`).
#[must_use]
pub fn compute_canonical_worktree_path(root: &Path, repo_dir: &Path, branch: &str) -> PathBuf {
    let repo_name = repo_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let repo_slug = sanitize_path_slug(repo_name, "repo");
    let branch_slug = sanitize_path_slug(branch, "worktree");
    root.join(repo_slug).join(branch_slug)
}

/// Validates a user-supplied Git branch name against standard `git check-ref-format` rules.
pub fn validate_git_branch_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Branch name cannot be empty".to_string());
    }
    if name.starts_with('-') || name.starts_with('/') || name.starts_with('.') {
        return Err(format!("Invalid branch name '{name}'"));
    }
    if name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name == "@"
    {
        return Err(format!("Invalid branch name '{name}'"));
    }
    if name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.contains("/.")
        || name.chars().any(|c| {
            c.is_whitespace()
                || c.is_ascii_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
    {
        return Err(format!("Invalid branch name '{name}'"));
    }
    Ok(name.to_string())
}

/// Creates a new local Git branch from current `HEAD` and checks it out (`git checkout -b <branch>`).
pub fn git_create_and_checkout_branch(dir: &Path, branch: &str) -> Result<String, String> {
    let clean = validate_git_branch_name(branch)?;
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["checkout", "-b", &clean])
        .output()
        .map_err(|e| format!("git checkout -b failed to spawn: {e}"))?;
    if out.status.success() {
        Ok(clean)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("git checkout -b {clean} failed")
        } else {
            stderr
        })
    }
}

/// Prunes stale worktree administrative metadata (`git worktree prune`).
pub fn git_worktree_prune(repo_dir: &Path) {
    let _ = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["worktree", "prune"])
        .output();
}

/// Shortens an absolute path for display by collapsing a leading `$HOME` prefix into `~`.
#[must_use]
pub fn shorten_display_path(path: &Path) -> String {
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
        && let Ok(rel) = path.strip_prefix(Path::new(&home))
    {
        let rel_str = rel.to_string_lossy();
        if rel_str.is_empty() {
            return "~".to_string();
        }
        return format!("~/{rel_str}");
    }
    path.display().to_string()
}

/// Compares two directory paths accounting for symlinks / canonical forms when both exist.
#[must_use]
pub fn paths_refer_to_same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}
