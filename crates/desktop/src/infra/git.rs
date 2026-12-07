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

/// Detects the current Git branch for `dir` (including unborn branches right after `git init`).
#[must_use]
pub fn detect_git_branch(dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()?;
    if out.status.success() {
        let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !branch.is_empty() {
            return Some(branch);
        }
    }
    let sym = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .ok()?;
    if !sym.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&sym.stdout).trim().to_string();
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

/// Normalizes a raw clone input (`owner/repo`, `https://...`, or `git@...`) into `(url, dir_name)`.
pub fn normalize_clone_target(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a Git URL or GitHub owner/repo in the search box first".to_string());
    }
    let url = if trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("ssh://")
        || trimmed.starts_with("git@")
    {
        trimmed.to_string()
    } else if trimmed.split('/').count() == 2 && !trimmed.contains(char::is_whitespace) {
        format!("https://github.com/{trimmed}.git")
    } else {
        return Err(format!(
            "Unsupported Git clone target '{trimmed}' (expected https://..., git@..., or owner/repo)"
        ));
    };
    let tail = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("repo")
        .trim_end_matches(".git");
    let dir_name: String = tail
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    if dir_name.is_empty() || dir_name == "." || dir_name == ".." {
        return Err("Could not derive target folder name from Git URL".to_string());
    }
    Ok((url, dir_name))
}

/// Clones a real remote Git repository into `dest_parent/<repo_name>` and returns its local path.
pub fn git_clone_repo(raw_url: &str, dest_parent: &Path) -> Result<PathBuf, String> {
    let (url, dir_name) = normalize_clone_target(raw_url)?;
    std::fs::create_dir_all(dest_parent)
        .map_err(|e| format!("failed creating workspace root {}: {e}", dest_parent.display()))?;
    let dest = dest_parent.join(&dir_name);
    if dest.exists() {
        if dest.join(".git").exists() {
            return Ok(dest);
        }
        return Err(format!("Destination {} already exists", dest.display()));
    }
    let out = Command::new("git")
        .args(["clone", "--"])
        .arg(&url)
        .arg(&dest)
        .output()
        .map_err(|e| format!("failed running git clone: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "git clone failed".to_string()
        } else {
            stderr
        });
    }
    Ok(dest)
}

/// Builds a GitHub/GitLab compare PR URL from `origin` remote URL and branch name.
#[must_use]
pub fn build_compare_pr_url(remote_url: &str, branch: &str, title: &str) -> Option<String> {
    let trimmed = remote_url.trim().trim_end_matches('/').trim_end_matches(".git");
    let https_base = if let Some(rest) = trimmed.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        format!("https://{host}/{path}")
    } else if let Some(rest) = trimmed.strip_prefix("ssh://git@") {
        format!("https://{rest}")
    } else if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_string()
    } else {
        return None;
    };
    let encoded_title: String = title
        .trim()
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".to_string(),
            other => format!("%{other:02X}"),
        })
        .collect();
    if https_base.contains("gitlab") {
        Some(format!(
            "{https_base}/-/merge_requests/new?merge_request%5Bsource_branch%5D={branch}"
        ))
    } else if encoded_title.is_empty() {
        Some(format!("{https_base}/compare/{branch}?expand=1"))
    } else {
        Some(format!(
            "{https_base}/compare/{branch}?expand=1&title={encoded_title}"
        ))
    }
}

/// Result of pushing the active branch and creating (or preparing) a Pull Request.
#[derive(Clone, Debug)]
pub struct SmartPrOutcome {
    pub branch: String,
    pub url: String,
    pub created_via_gh: bool,
}

/// Pushes the active branch to `origin`, attempts non-blocking `gh pr create` (with DBus/prompt
/// disabled so locked Linux keyrings never hang), and falls back to the compare PR URL.
pub fn git_push_and_smart_pr(dir: &Path, title: &str) -> Result<SmartPrOutcome, String> {
    let branch = detect_git_branch(dir).ok_or_else(|| "Not a Git repository".to_string())?;
    let push_out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["push", "-u", "origin", &branch])
        .output()
        .map_err(|e| format!("failed running git push: {e}"))?;
    if !push_out.status.success() {
        let stderr = String::from_utf8_lossy(&push_out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git push origin {branch} failed")
        } else {
            stderr
        });
    }

    let clean_title = if title.trim().is_empty() {
        format!("feat: {branch}")
    } else {
        title.trim().to_string()
    };

    // Attempt `gh pr create` with locked-keyring protection (never blocks on Secret Service).
    if let Ok(gh_out) = Command::new("gh")
        .current_dir(dir)
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .env("GH_PROMPT_DISABLED", "1")
        .args(["pr", "create", "--title", &clean_title, "--body", "", "--head", &branch])
        .output()
        && gh_out.status.success()
    {
        let stdout = String::from_utf8_lossy(&gh_out.stdout).trim().to_string();
        if let Some(url) = stdout.lines().find(|l| l.starts_with("http")) {
            return Ok(SmartPrOutcome {
                branch,
                url: url.trim().to_string(),
                created_via_gh: true,
            });
        }
    }

    // Fallback: compute compare PR URL directly from `origin` remote.
    let remote_out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .output()
        .map_err(|e| format!("failed reading git origin: {e}"))?;
    let remote_url = String::from_utf8_lossy(&remote_out.stdout).trim().to_string();
    let url = build_compare_pr_url(&remote_url, &branch, &clean_title).ok_or_else(|| {
        format!("Pushed branch '{branch}', but could not derive PR URL from origin '{remote_url}'")
    })?;
    Ok(SmartPrOutcome {
        branch,
        url,
        created_via_gh: false,
    })
}

/// Creates (or reuses) a real Git worktree for `branch` at `worktree_path`.
pub fn git_worktree_add(
    repo_dir: &Path,
    branch: &str,
    worktree_path: &Path,
) -> Result<PathBuf, String> {
    if worktree_path.join(".git").exists() {
        return Ok(worktree_path.to_path_buf());
    }
    if let Some(parent) = worktree_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating worktree parent {}: {e}", parent.display()))?;
    }
    let existing_branches = git_list_branches(repo_dir);
    let out = if existing_branches.iter().any(|b| b == branch) {
        Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["worktree", "add"])
            .arg(worktree_path)
            .arg(branch)
            .output()
    } else {
        Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["worktree", "add", "-b", branch])
            .arg(worktree_path)
            .output()
    }
    .map_err(|e| format!("failed running git worktree add: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git worktree add failed for branch {branch}")
        } else {
            stderr
        });
    }
    Ok(worktree_path.to_path_buf())
}

/// Removes a Git worktree cleanly (`git worktree remove --force`).
pub fn git_worktree_remove(repo_dir: &Path, worktree_path: &Path) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["worktree", "remove", "--force"])
        .arg(worktree_path)
        .output()
        .map_err(|e| format!("failed running git worktree remove: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git worktree remove failed for {}", worktree_path.display())
        } else {
            stderr
        });
    }
    Ok(())
}

/// Merges a worktree branch into `repo_dir`'s active base branch (aborting cleanly on conflict).
pub fn git_worktree_merge_into_base(repo_dir: &Path, branch: &str) -> Result<String, String> {
    let base = detect_git_branch(repo_dir).ok_or_else(|| "Not a Git repository".to_string())?;
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args([
            "merge",
            "--no-ff",
            branch,
            "-m",
            &format!("Merge worktree branch {branch} into {base}"),
        ])
        .output()
        .map_err(|e| format!("failed running git merge: {e}"))?;
    if !out.status.success() {
        let _ = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["merge", "--abort"])
            .output();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("Merge conflict merging {branch} into {base} (aborted cleanly)")
        } else {
            format!("{stderr} (merge aborted cleanly)")
        });
    }
    Ok(format!("Merged {branch} into {base}"))
}

/// Snapshot metadata produced by [`git_create_checkpoint`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitCheckpointSnapshot {
    pub git_ref: String,
    pub files_changed: usize,
    pub added: usize,
    pub removed: usize,
}

/// Creates a non-destructive Git checkpoint SHA for `repo_dir` without moving `HEAD` or
/// polluting `git stash list`.
///
/// When the working tree has tracked modifications, `git stash create` captures the exact
/// working tree + index state into a dangling commit SHA. When clean, returns short `HEAD`.
pub fn git_create_checkpoint(repo_dir: &Path) -> Result<GitCheckpointSnapshot, String> {
    if detect_git_branch(repo_dir).is_none() {
        return Err("Not a Git repository".to_owned());
    }
    let snap = inspect_workspace_git(repo_dir);
    let stash_out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["stash", "create", "qioqio-checkpoint"])
        .output()
        .map_err(|e| format!("failed running git stash create: {e}"))?;
    let stash_sha = String::from_utf8_lossy(&stash_out.stdout).trim().to_owned();
    let git_ref = if stash_out.status.success() && !stash_sha.is_empty() {
        stash_sha.chars().take(12).collect()
    } else {
        let head_out = Command::new("git")
            .arg("-C")
            .arg(repo_dir)
            .args(["rev-parse", "--short=12", "HEAD"])
            .output()
            .map_err(|e| format!("failed reading HEAD: {e}"))?;
        if !head_out.status.success() {
            return Err("Repository has no commits yet".to_owned());
        }
        String::from_utf8_lossy(&head_out.stdout).trim().to_owned()
    };
    Ok(GitCheckpointSnapshot {
        git_ref,
        files_changed: snap.files.len(),
        added: snap.total_added,
        removed: snap.total_removed,
    })
}

/// Restores tracked files in `repo_dir` to `git_ref` without moving the active branch pointer.
///
/// Captures a safety backup SHA via `git stash create` first when local edits exist, returning
/// `Ok(Some(backup_sha))` so nothing is silently lost.
pub fn git_restore_checkpoint(repo_dir: &Path, git_ref: &str) -> Result<Option<String>, String> {
    let clean_ref = git_ref.trim();
    if clean_ref.is_empty() {
        return Err("Empty checkpoint ref".to_owned());
    }
    let verify = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["rev-parse", "--verify", &format!("{clean_ref}^{{commit}}")])
        .output()
        .map_err(|e| format!("failed verifying checkpoint ref: {e}"))?;
    if !verify.status.success() {
        return Err(format!(
            "Checkpoint ref `{clean_ref}` not found in repository"
        ));
    }

    let backup_out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["stash", "create", "qioqio-pre-restore-backup"])
        .output()
        .ok();
    let backup_sha = backup_out
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(12).collect::<String>());

    let restore = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["checkout", clean_ref, "--", "."])
        .output()
        .map_err(|e| format!("failed restoring checkpoint: {e}"))?;
    if !restore.status.success() {
        let stderr = String::from_utf8_lossy(&restore.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("git checkout {clean_ref} -- . failed")
        } else {
            stderr
        });
    }
    Ok(backup_sha)
}

/// Lists files modified between `git_ref` and the current working tree using `git diff --numstat`.
/// Returns `(path, added, removed)` pairs.
#[must_use]
pub fn git_changed_files_since_ref(repo_dir: &Path, git_ref: &str) -> Vec<(String, usize, usize)> {
    let clean_ref = git_ref.trim();
    if clean_ref.is_empty() || detect_git_branch(repo_dir).is_none() {
        return Vec::new();
    }
    let Ok(out) = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["diff", "--numstat", clean_ref])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let added = parts.next()?.trim().parse::<usize>().unwrap_or(0);
            let removed = parts.next()?.trim().parse::<usize>().unwrap_or(0);
            let path = parts.next()?.trim().to_owned();
            if path.is_empty() {
                None
            } else {
                Some((path, added, removed))
            }
        })
        .collect()
}

/// Initializes a brand-new real local Git repository under `parent_dir/<slug>` with an initial
/// `README.md` so Command Palette `New project` never creates fake mock paths.
pub fn git_init_new_project(parent_dir: &Path, raw_name: &str) -> Result<PathBuf, String> {
    let clean: String = raw_name
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    let slug = if clean.is_empty() {
        format!(
            "qioqio-project-{}",
            &uuid::Uuid::new_v4().to_string()[..6]
        )
    } else {
        clean
    };
    let target = parent_dir.join(&slug);
    std::fs::create_dir_all(&target)
        .map_err(|e| format!("failed creating {}: {e}", target.display()))?;
    let init = Command::new("git")
        .arg("-C")
        .arg(&target)
        .args(["init", "-b", "main"])
        .output()
        .map_err(|e| format!("failed running git init: {e}"))?;
    if !init.status.success() {
        let stderr = String::from_utf8_lossy(&init.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "git init failed".to_owned()
        } else {
            stderr
        });
    }
    let readme = target.join("README.md");
    if !readme.exists() {
        let _ = std::fs::write(&readme, format!("# {slug}\n"));
    }
    Ok(target)
}

/// Lists recent Git commits `(short_sha, subject)` for real `#` context mentions in Composer.
#[must_use]
pub fn git_recent_commits(repo_dir: &Path, limit: usize) -> Vec<(String, String)> {
    let out = match Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args([
            "log",
            &format!("-n{limit}"),
            "--format=%h%x09%s",
        ])
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let (sha, subj) = line.split_once('\t')?;
            let sha = sha.trim();
            let subj = subj.trim();
            if sha.is_empty() {
                None
            } else {
                Some((sha.to_owned(), subj.to_owned()))
            }
        })
        .collect()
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

    #[test]
    fn normalizes_clone_targets_and_builds_compare_pr_urls() {
        let (url, dir) = normalize_clone_target("hashing-lab/QioQio").expect("slug");
        assert_eq!(url, "https://github.com/hashing-lab/QioQio.git");
        assert_eq!(dir, "QioQio");

        let (ssh_url, ssh_dir) =
            normalize_clone_target("git@github.com:Jayl1n/zcode-acp.git").expect("ssh");
        assert_eq!(ssh_url, "git@github.com:Jayl1n/zcode-acp.git");
        assert_eq!(ssh_dir, "zcode-acp");

        let compare = build_compare_pr_url(
            "git@github.com:hashing-lab/QioQio.git",
            "feat/v08",
            "Release v0.8",
        )
        .expect("compare url");
        assert_eq!(
            compare,
            "https://github.com/hashing-lab/QioQio/compare/feat/v08?expand=1&title=Release+v0.8"
        );
    }

    #[test]
    fn creates_merges_and_removes_real_git_worktree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |cwd: &Path, args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?} failed");
        };
        run(&repo, &["init", "-b", "main"]);
        run(&repo, &["config", "user.email", "test@qioqio.local"]);
        run(&repo, &["config", "user.name", "QioQio Test"]);
        std::fs::write(repo.join("README.md"), "# Base\n").unwrap();
        run(&repo, &["add", "README.md"]);
        run(&repo, &["commit", "-m", "initial"]);

        let wt_path = dir.path().join("wt-feature");
        let created = git_worktree_add(&repo, "qioqio/wt-test", &wt_path).expect("worktree add");
        assert_eq!(created, wt_path);
        assert_eq!(detect_git_branch(&wt_path).as_deref(), Some("qioqio/wt-test"));

        // Make a commit inside the isolated worktree
        std::fs::write(wt_path.join("worktree.txt"), "isolated change\n").unwrap();
        run(&wt_path, &["add", "worktree.txt"]);
        run(&wt_path, &["commit", "-m", "feat: worktree commit"]);

        // Merge back into main and remove worktree
        let merged = git_worktree_merge_into_base(&repo, "qioqio/wt-test").expect("merge");
        assert!(merged.contains("qioqio/wt-test"));
        assert!(repo.join("worktree.txt").is_file());

        git_worktree_remove(&repo, &wt_path).expect("worktree remove");
        assert!(!wt_path.exists());
    }

    #[test]
    fn creates_and_restores_non_destructive_git_checkpoint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        let run = |args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .expect("git");
            assert!(st.success(), "git {args:?} failed");
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@qioqio.local"]);
        run(&["config", "user.name", "QioQio Test"]);
        std::fs::write(repo.join("notes.txt"), "v1\n").unwrap();
        run(&["add", "notes.txt"]);
        run(&["commit", "-m", "init"]);

        std::fs::write(repo.join("notes.txt"), "v2-checkpoint\n").unwrap();
        let cp = git_create_checkpoint(repo).expect("create checkpoint");
        assert_eq!(cp.files_changed, 1);
        assert!(!cp.git_ref.is_empty());

        std::fs::write(repo.join("notes.txt"), "v3-later\n").unwrap();
        let backup = git_restore_checkpoint(repo, &cp.git_ref).expect("restore checkpoint");
        assert!(backup.is_some());
        assert_eq!(
            std::fs::read_to_string(repo.join("notes.txt")).unwrap(),
            "v2-checkpoint\n"
        );
    }

    #[test]
    fn initializes_new_git_project_and_lists_recent_commits() {
        let base = tempfile::tempdir().expect("tempdir");
        let created = git_init_new_project(base.path(), "Demo App!").expect("init");
        assert!(created.ends_with("demo-app"));
        assert!(created.join("README.md").is_file());
        assert_eq!(detect_git_branch(&created).as_deref(), Some("main"));

        for args in [
            &["config", "user.email", "test@qioqio.local"][..],
            &["config", "user.name", "QioQio Test"],
            &["add", "README.md"],
            &["commit", "-m", "chore: initial readme"],
        ] {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&created)
                    .args(args)
                    .status()
                    .expect("git")
                    .success()
            );
        }
        let commits = git_recent_commits(&created, 5);
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].1, "chore: initial readme");
    }
}
