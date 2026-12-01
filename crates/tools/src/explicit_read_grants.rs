//! Session-scoped explicit read grants populated when a user references a
//! concrete file or directory via `@<path>` in interactive input.
//!
//! Grants apply **strictly to read-only operations** (`read`, `audited_rg`,
//! `ast_grep_wrapper`, `glob`, etc.) and NEVER exempt write/mutation tools
//! (`write`, `hashline_edit`, `apply_patch`, `bash_pty`, ...).
//!
//! Both the lexical/resolved path and its `std::fs::canonicalize` real path
//! are stored so symlinked roots (e.g. macOS `/var` -> `/private/var`) match
//! deterministically.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use qioqio_core::SessionId;

fn registry() -> &'static RwLock<BTreeMap<SessionId, BTreeSet<PathBuf>>> {
    static GRANTS: OnceLock<RwLock<BTreeMap<SessionId, BTreeSet<PathBuf>>>> = OnceLock::new();
    GRANTS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Expands a leading `~` / `~/` path using `$HOME` (or `%USERPROFILE%`).
pub fn expand_tilde_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~"
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home);
    }
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

/// Records one or more explicit read-only path grants for `session_id`, storing
/// both each supplied path and its canonical real path (when accessible).
pub fn grant_session_read_paths(
    session_id: &SessionId,
    paths: impl IntoIterator<Item = PathBuf>,
) {
    let Ok(mut guard) = registry().write() else {
        return;
    };
    let set = guard.entry(session_id.clone()).or_default();
    for path in paths {
        if path.as_os_str().is_empty() {
            continue;
        }
        if let Ok(canon) = std::fs::canonicalize(&path) {
            set.insert(canon);
        }
        set.insert(path);
    }
}

/// Returns `true` if `candidate` (or its canonicalized path) equals or resides
/// inside any path explicitly read-granted for `session_id`.
pub fn is_session_read_granted(session_id: &SessionId, candidate: &Path) -> bool {
    let Ok(guard) = registry().read() else {
        return false;
    };
    let Some(set) = guard.get(session_id) else {
        return false;
    };
    if set.is_empty() {
        return false;
    }
    if set.iter().any(|granted| candidate.starts_with(granted)) {
        return true;
    }
    if let Ok(canon) = std::fs::canonicalize(candidate)
        && set.iter().any(|granted| canon.starts_with(granted))
    {
        return true;
    }
    false
}

/// Lists all currently active explicit read-grant paths for `session_id`.
pub fn list_session_read_grants(session_id: &SessionId) -> Vec<PathBuf> {
    registry()
        .read()
        .ok()
        .and_then(|g| g.get(session_id).map(|s| s.iter().cloned().collect()))
        .unwrap_or_default()
}

/// Clears all explicit read grants for `session_id` (e.g. on `/new` or teardown).
pub fn clear_session_read_grants(session_id: &SessionId) {
    if let Ok(mut guard) = registry().write() {
        guard.remove(session_id);
    }
}
