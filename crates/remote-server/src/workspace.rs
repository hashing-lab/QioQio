//! Cross-platform (Linux / macOS / Windows) workspace filesystem and Git operations executed
//! locally on the remote host with mandatory outbound secret redaction.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use qioqio_daemon::{
    DaemonError, DaemonResult, OutboundRedactor, RemoteDirEntry, RemoteGitFileEntry,
    RemoteGitStatus, RemotePath,
};
use tokio::process::Command;

/// Hard upper bound on a single `ReadFileRange` reply (2 MiB).
pub const MAX_READ_RANGE_BYTES: usize = 2 * 1024 * 1024;

/// Hard upper bound on a single `GitDiff` reply (2 MiB).
pub const MAX_GIT_DIFF_BYTES: usize = 2 * 1024 * 1024;

/// Resolves the remote host's default interactive shell across Unix and Windows.
#[must_use]
pub fn detect_default_shell() -> String {
    #[cfg(unix)]
    {
        if let Ok(sh) = std::env::var("SHELL")
            && !sh.trim().is_empty()
            && Path::new(&sh).is_file()
        {
            return sh;
        }
        for cand in ["/bin/zsh", "/bin/bash", "/usr/bin/bash", "/bin/sh"] {
            if Path::new(cand).is_file() {
                return cand.to_owned();
            }
        }
        "/bin/sh".to_owned()
    }
    #[cfg(windows)]
    {
        for cand in ["pwsh.exe", "powershell.exe", "cmd.exe"] {
            if which_on_path(cand).is_some() {
                return cand.to_owned();
            }
        }
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_owned())
    }
}

#[cfg(windows)]
fn which_on_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Expands leading `~`, `~/`, or `~\` using the remote host's `HOME` / `USERPROFILE`.
#[must_use]
pub fn expand_remote_path(raw: &RemotePath) -> PathBuf {
    let text = raw.as_str().trim();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok();
    if let Some(home_dir) = home {
        if text.is_empty() || text == "~" {
            return PathBuf::from(home_dir);
        }
        if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            return PathBuf::from(home_dir).join(rest);
        }
    }
    if text.is_empty() {
        return std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    }
    PathBuf::from(text)
}

/// Lists directory contents on the remote host (directories first, then case-insensitive name).
/// On Windows, passing an empty path or `"/"` enumerates available drive roots (`C:\`, `D:\`, ...).
pub fn list_dir(
    path: Option<&RemotePath>,
    include_hidden: bool,
) -> DaemonResult<(RemotePath, Vec<RemoteDirEntry>)> {
    #[cfg(windows)]
    if let Some(p) = path
        && (p.as_str() == "/" || p.as_str() == "\\")
    {
        let mut drives = Vec::new();
        for letter in b'A'..=b'Z' {
            let root = format!("{}:\\", letter as char);
            if Path::new(&root).exists() {
                drives.push(RemoteDirEntry {
                    name: root.clone(),
                    path: RemotePath::from(root),
                    is_dir: true,
                    is_symlink: false,
                    size_bytes: 0,
                });
            }
        }
        return Ok((RemotePath::from("\\"), drives));
    }

    let resolved = match path {
        Some(p) => expand_remote_path(p),
        None => expand_remote_path(&RemotePath::from("~")),
    };
    let canonical = fs::canonicalize(&resolved).unwrap_or(resolved);
    if !canonical.is_dir() {
        return Err(DaemonError::InvalidTarget(format!(
            "remote path '{}' is not a directory",
            canonical.display()
        )));
    }

    let mut entries = Vec::new();
    for item in fs::read_dir(&canonical)? {
        let Ok(entry) = item else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path()).ok();
        let is_symlink = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
        let target_meta = fs::metadata(entry.path()).ok().or(meta);
        let is_dir = target_meta.as_ref().is_some_and(std::fs::Metadata::is_dir);
        let size_bytes = target_meta.as_ref().map_or(0, std::fs::Metadata::len);
        entries.push(RemoteDirEntry {
            name,
            path: RemotePath::from(entry.path().display().to_string()),
            is_dir,
            is_symlink,
            size_bytes,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    Ok((RemotePath::from(canonical.display().to_string()), entries))
}

/// Reads a bounded slice of a remote file, sniffing binary content and scrubbing secrets via
/// `redactor`.
pub fn read_file_range(
    path: &RemotePath,
    offset: u64,
    max_bytes: usize,
    redactor: &dyn OutboundRedactor,
) -> DaemonResult<(RemotePath, String, bool, u64, bool)> {
    let resolved = expand_remote_path(path);
    let canonical = fs::canonicalize(&resolved).unwrap_or(resolved);
    let meta = fs::metadata(&canonical)?;
    if !meta.is_file() {
        return Err(DaemonError::InvalidTarget(format!(
            "remote path '{}' is not a regular file",
            canonical.display()
        )));
    }
    let total_bytes = meta.len();
    let clamped = max_bytes.clamp(1, MAX_READ_RANGE_BYTES);

    let mut file = File::open(&canonical)?;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset.min(total_bytes)))?;
    }
    let mut buf = vec![0u8; clamped];
    let n = file.read(&mut buf)?;
    buf.truncate(n);

    let is_binary = buf.iter().take(8192).any(|&b| b == 0);
    let truncated = offset.saturating_add(n as u64) < total_bytes;
    let content = if is_binary {
        String::new()
    } else {
        let raw_text = String::from_utf8_lossy(&buf);
        redactor.redact_text(&raw_text)
    };

    Ok((
        RemotePath::from(canonical.display().to_string()),
        content,
        truncated,
        total_bytes,
        is_binary,
    ))
}

/// Computes structured Git status for `workdir` using `git -c core.quotepath=false`.
pub async fn git_status(workdir: &RemotePath) -> DaemonResult<RemoteGitStatus> {
    let dir = expand_remote_path(workdir);
    if !dir.is_dir() {
        return Err(DaemonError::InvalidTarget(format!(
            "remote workdir '{}' does not exist",
            dir.display()
        )));
    }

    let out = run_git(&dir, &["status", "--porcelain=v2", "--branch"]).await;
    let Ok(stdout) = out else {
        return Ok(RemoteGitStatus::default());
    };

    let mut status = RemoteGitStatus {
        is_git_repo: true,
        ..RemoteGitStatus::default()
    };
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            if rest != "(detached)" {
                status.branch = Some(rest.trim().to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.oid ") {
            if rest != "(initial)" {
                status.head_sha = Some(rest.trim().to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for tok in rest.split_whitespace() {
                if let Some(n) = tok.strip_prefix('+') {
                    status.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = tok.strip_prefix('-') {
                    status.behind = n.parse().unwrap_or(0);
                }
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            status.untracked.push(path.to_owned());
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            let mut parts = line.splitn(9, ' ');
            let _rec = parts.next();
            let xy = parts.next().unwrap_or("..");
            let path_field = parts.nth(6).unwrap_or("");
            let file_path = path_field.split('\t').next().unwrap_or(path_field);
            let mut chars = xy.chars();
            let x = chars.next().unwrap_or('.');
            let y = chars.next().unwrap_or('.');
            if x != '.' {
                status.staged.push(RemoteGitFileEntry {
                    path: file_path.to_owned(),
                    status: x.to_string(),
                });
            }
            if y != '.' {
                status.unstaged.push(RemoteGitFileEntry {
                    path: file_path.to_owned(),
                    status: y.to_string(),
                });
            }
        }
    }
    Ok(status)
}

/// Computes a bounded, redacted unified Git diff on the remote host.
pub async fn git_diff(
    workdir: &RemotePath,
    path: Option<&str>,
    staged: bool,
    max_bytes: Option<usize>,
    redactor: &dyn OutboundRedactor,
) -> DaemonResult<(String, bool)> {
    let dir = expand_remote_path(workdir);
    if !dir.is_dir() {
        return Err(DaemonError::InvalidTarget(format!(
            "remote workdir '{}' does not exist",
            dir.display()
        )));
    }

    let mut args = vec!["diff", "--no-color"];
    if staged {
        args.push("--cached");
    }
    if let Some(p) = path.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--");
        args.push(p);
    }

    let raw = run_git(&dir, &args).await?;
    let limit = max_bytes.unwrap_or(512 * 1024).clamp(1, MAX_GIT_DIFF_BYTES);
    let truncated = raw.len() > limit;
    let slice = if truncated {
        let mut end = limit;
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        &raw[..end]
    } else {
        raw.as_str()
    };
    Ok((redactor.redact_text(slice), truncated))
}

async fn run_git(dir: &Path, args: &[&str]) -> DaemonResult<String> {
    let output = Command::new("git")
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;
    if !output.status.success() {
        return Err(DaemonError::Backend(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
