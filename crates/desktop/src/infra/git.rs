//! Real local Git inspection (`git status` + unified `git diff`) backing `DiffPanel`
//! and live Project branch detection.

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::domain::{DiffFile, DiffHunk, DiffLine, DiffLineKind, FileChangeStatus};

/// Live Git summary for a real workspace directory on disk.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceGitSnapshot {
    pub is_git_repo: bool,
    pub branch: String,
    pub files: Vec<DiffFile>,
    pub total_added: usize,
    pub total_removed: usize,
}

/// Expands a leading `~` and returns `Some(PathBuf)` only when the directory exists on disk.
#[must_use]
pub fn resolve_existing_dir(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = std::env::var("HOME").ok()?;
        PathBuf::from(home).join(rest)
    } else if trimmed == "~" {
        PathBuf::from(std::env::var("HOME").ok()?)
    } else {
        PathBuf::from(trimmed)
    };
    path.is_dir().then_some(path)
}

/// Detects the current Git branch for `dir`, returning `"main"` if not a Git repo.
#[must_use]
pub fn detect_git_branch(dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!branch.is_empty()).then_some(branch)
}

/// Runs real `git diff` + `git status --porcelain` in `dir` and converts the result into
/// `DiffFile` entries for `DiffPanel`.
#[must_use]
pub fn inspect_workspace_git(dir: &Path) -> WorkspaceGitSnapshot {
    let Some(branch) = detect_git_branch(dir) else {
        return WorkspaceGitSnapshot::default();
    };

    // Prefer `git diff HEAD -U3` (covers both staged + unstaged); fall back to `git diff -U3`
    // for brand-new repos without an initial commit.
    let diff_out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["diff", "HEAD", "-U3", "--no-color"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .or_else(|| {
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["diff", "-U3", "--no-color"])
                .output()
                .ok()
        });

    let mut files = diff_out
        .map(|o| parse_unified_diff(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();

    // Mark files that are currently staged in the Git index (`git diff --cached --name-only`).
    if let Ok(cached_out) = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["diff", "--cached", "--name-only"])
        .output()
        && cached_out.status.success()
    {
        let staged_paths: std::collections::HashSet<String> = String::from_utf8_lossy(&cached_out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        for f in &mut files {
            if staged_paths.contains(&f.path) {
                f.staged = true;
                for h in &mut f.hunks {
                    h.staged = true;
                }
            }
        }
    }

    // Include untracked files from `git status --porcelain` so newly created agent files appear immediately.
    if let Ok(status_out) = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain"])
        .output()
        && status_out.status.success()
    {
        let text = String::from_utf8_lossy(&status_out.stdout);
        for line in text.lines() {
            if let Some(rel) = line.strip_prefix("?? ") {
                let rel_clean = rel.trim().trim_matches('"');
                if rel_clean.is_empty() || files.iter().any(|f| f.path == rel_clean) {
                    continue;
                }
                let full = dir.join(rel_clean);
                if full.is_file()
                    && let Ok(content) = std::fs::read_to_string(&full)
                {
                    let lines: Vec<DiffLine> = content
                        .lines()
                        .take(200)
                        .enumerate()
                        .map(|(i, l)| DiffLine {
                            kind: DiffLineKind::Added,
                            old_line: None,
                            new_line: Some(i + 1),
                            content: l.to_string(),
                        })
                        .collect();
                    let added = lines.len();
                    files.push(DiffFile {
                        id: format!("git-{}", rel_clean),
                        path: rel_clean.to_string(),
                        status: FileChangeStatus::Added,
                        staged: false,
                        language: language_from_path(rel_clean).to_string(),
                        added,
                        removed: 0,
                        hunks: vec![DiffHunk {
                            id: format!("hunk-{rel_clean}-0"),
                            header: format!("@@ -0,0 +1,{added} @@ (untracked)"),
                            staged: false,
                            lines,
                        }],
                        checkpoint_turn: None,
                    });
                }
            }
        }
    }

    let total_added = files.iter().map(|f| f.added).sum();
    let total_removed = files.iter().map(|f| f.removed).sum();

    WorkspaceGitSnapshot {
        is_git_repo: true,
        branch,
        files,
        total_added,
        total_removed,
    }
}

/// Parses standard `git diff -U3` unified diff text into structured [`DiffFile`] entries.
#[must_use]
pub fn parse_unified_diff(raw: &str) -> Vec<DiffFile> {
    let mut files = Vec::new();
    let mut current: Option<DiffFile> = None;
    let mut current_hunk: Option<DiffHunk> = None;
    let mut old_ln: usize = 0;
    let mut new_ln: usize = 0;

    let flush_hunk = |file: &mut Option<DiffFile>, hunk: &mut Option<DiffHunk>| {
        if let (Some(f), Some(h)) = (file.as_mut(), hunk.take()) {
            f.hunks.push(h);
        }
    };
    let flush_file = |files: &mut Vec<DiffFile>,
                      file: &mut Option<DiffFile>,
                      hunk: &mut Option<DiffHunk>| {
        flush_hunk(file, hunk);
        if let Some(f) = file.take() {
            files.push(f);
        }
    };

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(&mut files, &mut current, &mut current_hunk);
            let path = rest
                .split(" b/")
                .nth(1)
                .unwrap_or(rest)
                .trim()
                .to_string();
            current = Some(DiffFile {
                id: format!("git-{path}"),
                language: language_from_path(&path).to_string(),
                path,
                status: FileChangeStatus::Modified,
                staged: false,
                added: 0,
                removed: 0,
                hunks: Vec::new(),
                checkpoint_turn: None,
            });
            continue;
        }
        let Some(file) = current.as_mut() else {
            continue;
        };
        if line.starts_with("new file mode ") {
            file.status = FileChangeStatus::Added;
            continue;
        }
        if line.starts_with("deleted file mode ") {
            file.status = FileChangeStatus::Deleted;
            continue;
        }
        if line.starts_with("rename from ") {
            file.status = FileChangeStatus::Renamed;
            continue;
        }
        if line.starts_with("index ") || line.starts_with("--- ") || line.starts_with("+++ ") {
            continue;
        }
        if line.starts_with("@@ ") {
            flush_hunk(&mut current, &mut current_hunk);
            let (o, n) = parse_hunk_starts(line);
            old_ln = o;
            new_ln = n;
            let f = current.as_ref().expect("file");
            current_hunk = Some(DiffHunk {
                id: format!("hunk-{}-{}", f.path, f.hunks.len()),
                header: line.to_string(),
                staged: false,
                lines: Vec::new(),
            });
            continue;
        }
        let Some(hunk) = current_hunk.as_mut() else {
            continue;
        };
        if let Some(content) = line.strip_prefix('+') {
            hunk.lines.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(new_ln),
                content: content.to_string(),
            });
            new_ln += 1;
            file.added += 1;
        } else if let Some(content) = line.strip_prefix('-') {
            hunk.lines.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(old_ln),
                new_line: None,
                content: content.to_string(),
            });
            old_ln += 1;
            file.removed += 1;
        } else if let Some(content) = line.strip_prefix(' ') {
            hunk.lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(old_ln),
                new_line: Some(new_ln),
                content: content.to_string(),
            });
            old_ln += 1;
            new_ln += 1;
        }
    }

    flush_file(&mut files, &mut current, &mut current_hunk);
    files
}

fn parse_hunk_starts(header: &str) -> (usize, usize) {
    // Format: @@ -12,6 +14,8 @@ optional context
    let mut old_start = 1usize;
    let mut new_start = 1usize;
    for part in header.split_whitespace() {
        if let Some(rest) = part.strip_prefix('-')
            && let Some(num) = rest.split(',').next()
            && let Ok(parsed) = num.parse::<usize>()
        {
            old_start = parsed;
        } else if let Some(rest) = part.strip_prefix('+')
            && let Some(num) = rest.split(',').next()
            && let Ok(parsed) = num.parse::<usize>()
        {
            new_start = parsed;
        }
    }
    (old_start, new_start)
}

/// Stages (`git add -- <path>`) or unstages (`git reset HEAD -- <path>`) a file in a real repo.
pub fn git_stage_file(dir: &Path, rel_path: &str, stage: bool) -> Result<(), String> {
    let out = if stage {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["add", "--", rel_path])
            .output()
            .map_err(|e| format!("git add failed to spawn: {e}"))?
    } else {
        let reset = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["reset", "HEAD", "--", rel_path])
            .output()
            .map_err(|e| format!("git reset failed to spawn: {e}"))?;
        if reset.status.success() {
            reset
        } else {
            // Unborn HEAD fallback
            Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["rm", "--cached", "--", rel_path])
                .output()
                .map_err(|e| format!("git rm --cached failed to spawn: {e}"))?
        }
    };
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Commits currently staged changes (optionally staging all tracked/untracked changes if index is
/// empty) and returns the resulting short commit hash.
pub fn git_commit_staged(
    dir: &Path,
    message: &str,
    stage_all_if_none: bool,
) -> Result<String, String> {
    let clean_msg = message.trim();
    if clean_msg.is_empty() {
        return Err("Commit message cannot be empty".to_string());
    }
    let staged = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["diff", "--cached", "--name-only"])
        .output()
        .map_err(|e| format!("git diff --cached failed: {e}"))?;
    let has_staged = !String::from_utf8_lossy(&staged.stdout).trim().is_empty();
    if !has_staged {
        if stage_all_if_none {
            let add_all = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["add", "-A"])
                .output()
                .map_err(|e| format!("git add -A failed: {e}"))?;
            if !add_all.status.success() {
                return Err(String::from_utf8_lossy(&add_all.stderr).trim().to_string());
            }
        } else {
            return Err("No staged changes to commit".to_string());
        }
    }

    let commit_out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["commit", "-m", clean_msg])
        .output()
        .map_err(|e| format!("git commit failed to spawn: {e}"))?;
    if !commit_out.status.success() {
        let stderr = String::from_utf8_lossy(&commit_out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&commit_out.stdout).trim().to_string();
        return Err(if stderr.is_empty() { stdout } else { stderr });
    }

    let rev = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "HEAD".to_string());
    Ok(rev)
}

/// Lists workspace files relative to `dir` for real `@file` mention completion.
/// Uses `git ls-files --cached --others --exclude-standard` when inside a Git repo,
/// falling back to a bounded directory walk skipping `.git`, `target`, and `node_modules`.
#[must_use]
pub fn list_workspace_files(dir: &Path, limit: usize) -> Vec<String> {
    if limit == 0 || !dir.is_dir() {
        return Vec::new();
    }
    if detect_git_branch(dir).is_some()
        && let Ok(out) = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["ls-files", "--cached", "--others", "--exclude-standard"])
            .output()
        && out.status.success()
    {
        let mut files: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        files.sort();
        files.dedup();
        files.truncate(limit);
        return files;
    }

    let mut files = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back(dir.to_path_buf());
    while let Some(cur) = queue.pop_front() {
        if files.len() >= limit {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if path.is_dir() {
                if matches!(
                    name_s.as_ref(),
                    ".git" | "target" | "node_modules" | ".venv" | "dist" | "build"
                ) {
                    continue;
                }
                queue.push_back(path);
            } else if path.is_file()
                && let Ok(rel) = path.strip_prefix(dir)
            {
                files.push(rel.to_string_lossy().replace('\\', "/"));
                if files.len() >= limit {
                    break;
                }
            }
        }
    }
    files.sort();
    files
}

/// Lists local Git branches (`refs/heads/*`) for the repository at `dir`.
#[must_use]
pub fn git_list_branches(dir: &Path) -> Vec<String> {
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["for-each-ref", "--format=%(refname:short)", "refs/heads"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string)
        .collect()
}

/// Switches the active local Git repository to `branch`.
pub fn git_checkout_branch(dir: &Path, branch: &str) -> Result<(), String> {
    let trimmed = branch.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err("Invalid branch name".to_string());
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["checkout", trimmed])
        .output()
        .map_err(|e| format!("git checkout failed to spawn: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Builds a single-hunk unified patch and applies it to the Git index (`git apply --cached`).
/// When `unstage` is true, applies `--reverse` to unstage only that hunk.
pub fn git_stage_hunk(
    dir: &Path,
    rel_path: &str,
    hunk: &DiffHunk,
    unstage: bool,
) -> Result<(), String> {
    let mut patch = format!("--- a/{rel_path}\n+++ b/{rel_path}\n{}\n", hunk.header);
    for line in &hunk.lines {
        let prefix = match line.kind {
            DiffLineKind::Added => '+',
            DiffLineKind::Removed => '-',
            DiffLineKind::Context => ' ',
        };
        patch.push(prefix);
        patch.push_str(&line.content);
        patch.push('\n');
    }

    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["apply", "--cached", "--unidiff-zero"]);
    if unstage {
        cmd.arg("--reverse");
    }
    cmd.arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("git apply failed to spawn: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(patch.as_bytes())
            .map_err(|e| format!("failed writing hunk patch: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git apply wait failed: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[must_use]
pub fn language_from_path(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "ts" | "tsx" | "js" | "jsx" => "typescript",
        "py" => "python",
        "json" => "json",
        "sh" | "bash" | "zsh" => "bash",
        "toml" => "toml",
        "md" => "markdown",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_real_git_repo_modified_and_untracked_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@qioqio.local"]);
        run(&["config", "user.name", "QioQio Test"]);

        std::fs::write(dir.path().join("lib.rs"), "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n")
            .unwrap();
        run(&["add", "lib.rs"]);
        run(&["commit", "-m", "init"]);

        // Modify tracked file + create untracked file
        std::fs::write(
            dir.path().join("lib.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a.saturating_add(b)\n}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("notes.md"), "# Notes\nHello\n").unwrap();

        let snap = inspect_workspace_git(dir.path());
        assert!(snap.is_git_repo);
        assert_eq!(snap.branch, "main");
        assert_eq!(snap.files.len(), 2);

        let lib = snap.files.iter().find(|f| f.path == "lib.rs").expect("lib.rs diff");
        assert_eq!(lib.status, FileChangeStatus::Modified);
        assert_eq!(lib.language, "rust");
        assert_eq!(lib.added, 1);
        assert_eq!(lib.removed, 1);
        assert!(!lib.hunks.is_empty());

        let notes = snap.files.iter().find(|f| f.path == "notes.md").expect("notes.md untracked");
        assert_eq!(notes.status, FileChangeStatus::Added);
        assert_eq!(notes.added, 2);
        assert_eq!(snap.total_added, 3);
        assert_eq!(snap.total_removed, 1);

        // Stage lib.rs, verify staged flag in snapshot, unstage, then commit all
        git_stage_file(dir.path(), "lib.rs", true).expect("stage lib.rs");
        let snap_staged = inspect_workspace_git(dir.path());
        assert!(snap_staged.files.iter().find(|f| f.path == "lib.rs").unwrap().staged);
        git_stage_file(dir.path(), "lib.rs", false).expect("unstage lib.rs");
        let snap_unstaged = inspect_workspace_git(dir.path());
        assert!(!snap_unstaged.files.iter().find(|f| f.path == "lib.rs").unwrap().staged);

        let sha = git_commit_staged(dir.path(), "feat: saturate add and add notes", true)
            .expect("commit");
        assert!(!sha.is_empty());
        let snap_clean = inspect_workspace_git(dir.path());
        assert!(snap_clean.files.is_empty(), "repo should be clean after commit");
    }

    #[test]
    fn lists_workspace_files_switches_branches_and_stages_single_hunk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@qioqio.local"]);
        run(&["config", "user.name", "QioQio Test"]);

        // Create a 20-line file so edits at top and bottom produce 2 separate hunks
        let mut lines: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
        std::fs::write(dir.path().join("multi.txt"), lines.join("\n") + "\n").unwrap();
        run(&["add", "multi.txt"]);
        run(&["commit", "-m", "init multi"]);

        // Workspace file listing
        let files = list_workspace_files(dir.path(), 50);
        assert!(files.iter().any(|f| f == "multi.txt"));

        // Branch creation & checkout
        run(&["branch", "feature/phase2"]);
        let branches = git_list_branches(dir.path());
        assert!(branches.contains(&"main".to_string()));
        assert!(branches.contains(&"feature/phase2".to_string()));
        git_checkout_branch(dir.path(), "feature/phase2").expect("checkout feature/phase2");
        assert_eq!(detect_git_branch(dir.path()).as_deref(), Some("feature/phase2"));

        // Edit line 1 and line 20 -> 2 distinct hunks
        lines[0] = "line 1 CHANGED".to_string();
        lines[19] = "line 20 CHANGED".to_string();
        std::fs::write(dir.path().join("multi.txt"), lines.join("\n") + "\n").unwrap();

        let snap = inspect_workspace_git(dir.path());
        let file = snap.files.iter().find(|f| f.path == "multi.txt").unwrap();
        assert_eq!(file.hunks.len(), 2, "expected 2 hunks in multi.txt");

        // Stage ONLY hunk #0 via git_stage_hunk
        git_stage_hunk(dir.path(), "multi.txt", &file.hunks[0], false).expect("stage hunk 0");
        let cached = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["diff", "--cached"])
            .output()
            .expect("git diff --cached");
        let cached_txt = String::from_utf8_lossy(&cached.stdout);
        assert!(cached_txt.contains("line 1 CHANGED"));
        assert!(!cached_txt.contains("line 20 CHANGED"));

        // Unstage hunk #0
        git_stage_hunk(dir.path(), "multi.txt", &file.hunks[0], true).expect("unstage hunk 0");
        let cached_after = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["diff", "--cached"])
            .output()
            .expect("git diff --cached");
        assert!(String::from_utf8_lossy(&cached_after.stdout).trim().is_empty());
    }
}
