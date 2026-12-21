//! Task-scoped git worktree provisioning for Multi-Agent Room tasks.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use qioqio_core::SessionId;
use qioqio_daemon::local_session::RoomTaskWorktree;

const WORKTREES_DIR_NAME: &str = ".qioqio-worktrees";

/// Provisions a task-scoped git worktree under `<repo_root>/.qioqio-worktrees/room-<short_id>`
/// on branch `qioqio/room-<slug>-<short_id>`.
///
/// Gracefully returns `Ok(None)` when `repo_workdir` is not a git repository or has no commits
/// yet (unborn HEAD), so small non-git workspaces continue safely on the shared directory.
pub(super) async fn provision_task_worktree(
    repo_workdir: &Path,
    task_label: Option<&str>,
    member_id: &str,
    member_handle: &str,
) -> Result<Option<RoomTaskWorktree>> {
    let workdir = repo_workdir.to_path_buf();
    let label = task_label.map(str::to_owned);
    let mid = member_id.to_owned();
    let handle = member_handle.to_owned();
    tokio::task::spawn_blocking(move || {
        provision_task_worktree_sync(&workdir, label.as_deref(), &mid, &handle)
    })
    .await
    .context("join git worktree provisioning task")?
}

pub(super) fn provision_task_worktree_sync(
    repo_workdir: &Path,
    task_label: Option<&str>,
    member_id: &str,
    member_handle: &str,
) -> Result<Option<RoomTaskWorktree>> {
    let Some(repo_root) = detect_git_repo_root(repo_workdir) else {
        return Ok(None);
    };
    if !has_valid_head(&repo_root) {
        return Ok(None);
    }

    ensure_worktrees_dir_excluded(&repo_root);
    let worktrees_root = repo_root.join(WORKTREES_DIR_NAME);
    fs::create_dir_all(&worktrees_root).with_context(|| {
        format!(
            "create room worktrees root '{}'",
            worktrees_root.display()
        )
    })?;

    let raw_id: String = SessionId::new()
        .as_str()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_lowercase())
        .take(8)
        .collect();
    let short_id = if raw_id.is_empty() {
        "00000000".to_owned()
    } else {
        raw_id
    };
    let slug = sanitize_slug(task_label, member_handle);
    let task_id = format!("room-{short_id}");
    let branch = format!("qioqio/room-{slug}-{short_id}");
    let worktree_path = worktrees_root.join(&task_id);

    let output = Command::new("git")
        .arg("-C")
        .arg(&repo_root)
        .args(["worktree", "add", "-b", &branch])
        .arg(&worktree_path)
        .arg("HEAD")
        .output()
        .context("invoke git worktree add")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "git worktree add failed for '{}': {}",
            branch,
            stderr.trim()
        );
    }

    let canonical_path =
        fs::canonicalize(&worktree_path).unwrap_or_else(|_| worktree_path.clone());
    Ok(Some(RoomTaskWorktree {
        task_id,
        branch,
        path: canonical_path.display().to_string(),
        member_id: Some(member_id.to_owned()),
        member_handle: Some(member_handle.to_owned()),
        summary: task_label.unwrap_or("").trim().to_owned(),
    }))
}

fn detect_git_repo_root(dir: &Path) -> Option<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let root = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if root.is_empty() {
        return None;
    }
    Some(PathBuf::from(root))
}

fn has_valid_head(repo_root: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .is_ok_and(|out| out.status.success())
}

fn ensure_worktrees_dir_excluded(repo_root: &Path) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .output();
    let Ok(out) = out else { return };
    if !out.status.success() {
        return;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if raw.is_empty() {
        return;
    }
    let exclude_path = {
        let p = PathBuf::from(&raw);
        if p.is_absolute() { p } else { repo_root.join(p) }
    };
    let pattern = format!("{WORKTREES_DIR_NAME}/");
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == pattern) {
        return;
    }
    if let Some(parent) = exclude_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude_path)
    {
        if !existing.is_empty() && !existing.ends_with('\n') {
            let _ = writeln!(file);
        }
        let _ = writeln!(file, "{pattern}");
    }
}

pub(super) fn sanitize_slug(task_label: Option<&str>, fallback_handle: &str) -> String {
    let source = task_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_handle);
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in source.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "task".to_owned()
    } else {
        trimmed
    }
}
