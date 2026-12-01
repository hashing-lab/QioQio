//! Claude Code-style `/add-dir <path>` and `--add-dir` multi-directory access.
//!
//! Grants both read (`explicit_read_grants`) and session sandbox write
//! (`PersistentSandboxPlugin::allow_session_path`) permissions for additional
//! workspace directories.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use qioqio_core::SessionId;

use crate::interactive::history::PersistentSandboxPlugin;

/// Expands `~/` and resolves a user-supplied directory path against `workdir`.
pub fn resolve_extra_dir(workdir: &Path, raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("usage: /add-dir <directory_path>");
    }
    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("cannot expand '~': HOME is not set"))?;
        home.join(rest)
    } else if trimmed == "~" {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("cannot expand '~': HOME is not set"))?
    } else {
        let p = PathBuf::from(trimmed);
        if p.is_absolute() { p } else { workdir.join(p) }
    };
    if !expanded.exists() {
        bail!("directory does not exist: '{}'", expanded.display());
    }
    if !expanded.is_dir() {
        bail!("path is not a directory: '{}'", expanded.display());
    }
    Ok(std::fs::canonicalize(&expanded).unwrap_or(expanded))
}

/// Grants session-scoped read + write access to `raw_path` and returns the canonical path.
pub fn grant_extra_dir(
    session_id: &SessionId,
    workdir: &Path,
    sandbox: &PersistentSandboxPlugin,
    raw_path: &str,
) -> Result<PathBuf> {
    let canon = resolve_extra_dir(workdir, raw_path)?;
    qioqio_tools::explicit_read_grants::grant_session_read_paths(session_id, [canon.clone()]);
    let allowed = sandbox.allow_session_path(&canon)?;
    Ok(allowed)
}

/// Formats the active working directory and any granted extra directories for `/add-dir`.
pub fn format_allowed_dirs(workdir: &Path, extra_paths: &[String]) -> String {
    let mut out = format!("Accessible workspace directories:\n  - {} (primary)\n", workdir.display());
    if extra_paths.is_empty() {
        let _ = writeln!(out, "  (no additional directories; use `/add-dir <path>` to add one)");
    } else {
        for p in extra_paths {
            let _ = writeln!(out, "  - {p} (added)");
        }
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_existing_relative_and_rejects_missing_or_file_paths() {
        let root = std::env::temp_dir().join(format!("qioqio_adddir_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sub = root.join("packages/shared");
        std::fs::create_dir_all(&sub).unwrap();
        let file = root.join("readme.md");
        std::fs::write(&file, "hi").unwrap();

        let resolved = resolve_extra_dir(&root, "packages/shared").expect("resolve relative dir");
        assert_eq!(resolved, std::fs::canonicalize(&sub).unwrap());
        assert!(resolve_extra_dir(&root, "missing_dir").is_err());
        assert!(resolve_extra_dir(&root, "readme.md").is_err());

        let formatted = format_allowed_dirs(&root, &[resolved.display().to_string()]);
        assert!(formatted.contains("(primary)"));
        assert!(formatted.contains("(added)"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
