//! Sandboxed thread-scoped workspace file listing and UTF-8 preview reading.
//!
//! Enforces strict canonical-path containment inside the thread's workspace root and reuses
//! `fs_browse::is_sensitive_name` so secrets (`.env`, `.ssh`, private keys, etc.) and symlink
//! escapes can never be enumerated or read remotely.

use std::path::{Component, Path, PathBuf};

use crate::error::{DaemonError, DaemonResult};

use super::bridge_dock::{RemoteThreadFileContent, RemoteThreadFileEntry};
use super::fs_browse::is_sensitive_name;

const MAX_DIR_ENTRIES: usize = 300;
const DEFAULT_MAX_FILE_BYTES: usize = 128 * 1024;

fn validate_rel_path(rel: &str) -> DaemonResult<PathBuf> {
    let trimmed = rel.trim().trim_start_matches('/');
    let path = PathBuf::from(trimmed);
    for comp in path.components() {
        match comp {
            Component::Normal(os) => {
                if os.to_str().is_some_and(is_sensitive_name) {
                    return Err(DaemonError::Unauthorized(
                        "access to sensitive path is forbidden".to_owned(),
                    ));
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DaemonError::Unauthorized(
                    "path traversal outside workspace root is forbidden".to_owned(),
                ));
            }
        }
    }
    Ok(path)
}

fn ensure_contained(canon_root: &Path, candidate: &Path) -> DaemonResult<PathBuf> {
    let canon = std::fs::canonicalize(candidate)
        .map_err(|e| DaemonError::InvalidTarget(format!("cannot access path: {e}")))?;
    if !canon.starts_with(canon_root) {
        return Err(DaemonError::Unauthorized(
            "resolved path escapes thread workspace root".to_owned(),
        ));
    }
    if let Ok(rel) = canon.strip_prefix(canon_root) {
        for comp in rel.components() {
            if let Component::Normal(os) = comp
                && os.to_str().is_some_and(is_sensitive_name)
            {
                return Err(DaemonError::Unauthorized(
                    "access to sensitive path is forbidden".to_owned(),
                ));
            }
        }
    }
    Ok(canon)
}

fn infer_language(rel_path: &str) -> String {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "ts" => "ts",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "js",
        "jsx" => "jsx",
        "py" => "python",
        "toml" => "toml",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        "sh" | "bash" | "zsh" => "bash",
        "css" => "css",
        "html" | "htm" => "html",
        "sql" => "sql",
        "go" => "go",
        "sol" => "solidity",
        _ => "text",
    }
    .to_owned()
}

/// Lists direct children (directories first, then files) inside `workdir / rel_dir`.
pub fn list_thread_files_sandboxed(
    workdir: &Path,
    rel_dir: Option<&str>,
) -> DaemonResult<(String, Vec<RemoteThreadFileEntry>)> {
    let canon_root = std::fs::canonicalize(workdir)
        .map_err(|e| DaemonError::InvalidTarget(format!("workspace root unavailable: {e}")))?;
    let rel_clean = rel_dir.unwrap_or("").trim().trim_matches('/');
    let rel_path = if rel_clean.is_empty() {
        PathBuf::new()
    } else {
        validate_rel_path(rel_clean)?
    };
    let target = ensure_contained(&canon_root, &canon_root.join(&rel_path))?;
    if !target.is_dir() {
        return Err(DaemonError::InvalidTarget("target path is not a directory".to_owned()));
    }

    let rd = std::fs::read_dir(&target)
        .map_err(|e| DaemonError::Backend(format!("failed reading directory: {e}")))?;
    let mut entries = Vec::new();
    for item in rd.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.is_empty() || is_sensitive_name(&name) || name == ".git" {
            continue;
        }
        let Ok(canon_child) = std::fs::canonicalize(item.path()) else {
            continue;
        };
        if !canon_child.starts_with(&canon_root) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon_child) else {
            continue;
        };
        let is_dir = meta.is_dir();
        let Ok(stripped) = canon_child.strip_prefix(&canon_root) else {
            continue;
        };
        entries.push(RemoteThreadFileEntry {
            name,
            rel_path: stripped.to_string_lossy().replace('\\', "/"),
            is_dir,
            size_bytes: if is_dir { 0 } else { meta.len() },
        });
        if entries.len() >= MAX_DIR_ENTRIES {
            break;
        }
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let current_dir = target
        .strip_prefix(&canon_root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    Ok((current_dir, entries))
}

/// Reads a bounded UTF-8 text preview of `workdir / rel_path` (blocks sensitive & binary files).
pub fn read_thread_file_sandboxed(
    workdir: &Path,
    rel_path: &str,
    max_bytes: Option<usize>,
) -> DaemonResult<RemoteThreadFileContent> {
    let canon_root = std::fs::canonicalize(workdir)
        .map_err(|e| DaemonError::InvalidTarget(format!("workspace root unavailable: {e}")))?;
    let clean = validate_rel_path(rel_path)?;
    if clean.as_os_str().is_empty() {
        return Err(DaemonError::InvalidTarget("rel_path must not be empty".to_owned()));
    }
    let target = ensure_contained(&canon_root, &canon_root.join(&clean))?;
    if !target.is_file() {
        return Err(DaemonError::InvalidTarget("target path is not a regular file".to_owned()));
    }
    let meta = std::fs::metadata(&target)
        .map_err(|e| DaemonError::Backend(format!("failed reading file metadata: {e}")))?;
    let size_bytes = meta.len();
    let limit = max_bytes.unwrap_or(DEFAULT_MAX_FILE_BYTES).clamp(1024, 256 * 1024);

    let mut file = std::fs::File::open(&target)
        .map_err(|e| DaemonError::Backend(format!("failed opening file: {e}")))?;
    let mut buf = Vec::with_capacity((size_bytes as usize).min(limit + 1));
    std::io::Read::read_to_end(&mut std::io::Read::take(&mut file, (limit + 1) as u64), &mut buf)
        .map_err(|e| DaemonError::Backend(format!("failed reading file: {e}")))?;
    let truncated = buf.len() > limit;
    if truncated {
        buf.truncate(limit);
    }
    if buf.iter().take(4096).any(|&b| b == 0) {
        return Err(DaemonError::InvalidTarget(
            "binary files cannot be previewed in text viewer".to_owned(),
        ));
    }
    let content = String::from_utf8_lossy(&buf).into_owned();
    let normalized_rel = target
        .strip_prefix(&canon_root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| rel_path.to_owned());
    Ok(RemoteThreadFileContent {
        language: infer_language(&normalized_rel),
        rel_path: normalized_rel,
        content,
        truncated,
        size_bytes,
    })
}
