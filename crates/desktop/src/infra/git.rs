//! Real local Git inspection (`git status` + unified `git diff`) backing `DiffPanel`
//! and live Project branch detection.

use std::path::{Path, PathBuf};
use std::process::Command;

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
    }
}
