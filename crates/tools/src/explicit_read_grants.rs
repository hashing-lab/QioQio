//! Session-scoped explicit read grants populated when a user references a
//! concrete file or directory via `@<path>` in interactive input.
//!
//! Grants apply **strictly to read-only operations** (`read`, `audited_rg`,
//! `ast_grep_wrapper`, `glob`, etc.) and NEVER exempt write/mutation tools
//! (`write`, `edit`, `bash_pty`, ...).
//!
//! Both the lexical/resolved path and its `std::fs::canonicalize` real path
//! are stored so symlinked roots (e.g. macOS `/var` -> `/private/var`) match
//! deterministically.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use qioqio_core::SessionId;

tokio::task_local! {
    static APPROVED_READS: (SessionId, Vec<PathBuf>);
    static APPROVED_SENSITIVE_READS: (SessionId, Vec<PathBuf>);
}

fn registry() -> &'static RwLock<BTreeMap<SessionId, BTreeSet<PathBuf>>> {
    static GRANTS: OnceLock<RwLock<BTreeMap<SessionId, BTreeSet<PathBuf>>>> = OnceLock::new();
    GRANTS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn external_read_paths_registry() -> &'static RwLock<BTreeMap<SessionId, BTreeSet<PathBuf>>> {
    static GRANTS: OnceLock<RwLock<BTreeMap<SessionId, BTreeSet<PathBuf>>>> = OnceLock::new();
    GRANTS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn external_reads_all_registry() -> &'static RwLock<BTreeSet<SessionId>> {
    static GRANTS: OnceLock<RwLock<BTreeSet<SessionId>>> = OnceLock::new();
    GRANTS.get_or_init(|| RwLock::new(BTreeSet::new()))
}

fn scenario_external_reads_registry() -> &'static RwLock<BTreeSet<SessionId>> {
    static GRANTS: OnceLock<RwLock<BTreeSet<SessionId>>> = OnceLock::new();
    GRANTS.get_or_init(|| RwLock::new(BTreeSet::new()))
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

/// Runs `run` with one-shot read-scope grants for `paths` bound strictly to this
/// task and `session_id` (used for HITL "Allow once" out-of-workspace reads).
/// Never exempts write tools, sensitive files, or sandbox `denied_paths`.
pub async fn with_approved_read_scope<F: Future>(
    session_id: &SessionId,
    paths: Vec<PathBuf>,
    run: F,
) -> F::Output {
    APPROVED_READS.scope((session_id.clone(), paths), run).await
}

/// Runs `run` with one-shot explicit sensitive-read grants for `paths` bound strictly to this
/// task and `session_id` (used when an interactive operator explicitly approves reading a
/// sensitive credential file such as `.env`, `~/.ssh/*`, or an `.aiignore` path via HITL).
pub async fn with_approved_sensitive_read_scope<F: Future>(
    session_id: &SessionId,
    paths: Vec<PathBuf>,
    run: F,
) -> F::Output {
    APPROVED_SENSITIVE_READS
        .scope((session_id.clone(), paths), run)
        .await
}

/// Returns `true` when `candidate` (or its canonical path) is covered by an active
/// task-local one-shot sensitive-read HITL approval for `session_id`.
pub fn is_sensitive_read_approved(session_id: &SessionId, candidate: &Path) -> bool {
    APPROVED_SENSITIVE_READS
        .try_with(|(owner, paths)| {
            if owner != session_id || paths.is_empty() {
                return false;
            }
            if paths.iter().any(|granted| candidate == granted || candidate.starts_with(granted)) {
                return true;
            }
            std::fs::canonicalize(candidate)
                .ok()
                .is_some_and(|canon| {
                    paths
                        .iter()
                        .any(|granted| canon == *granted || canon.starts_with(granted))
                })
        })
        .unwrap_or(false)
}

/// Returns `true` when `candidate` (or its canonical path) is covered by an active
/// task-local one-shot read grant for `session_id`.
pub fn is_one_shot_read_approved(session_id: &SessionId, candidate: &Path) -> bool {
    APPROVED_READS
        .try_with(|(owner, paths)| {
            if owner != session_id || paths.is_empty() {
                return false;
            }
            if paths.iter().any(|granted| candidate.starts_with(granted)) {
                return true;
            }
            std::fs::canonicalize(candidate)
                .ok()
                .is_some_and(|canon| paths.iter().any(|granted| canon.starts_with(granted)))
        })
        .unwrap_or(false)
}

/// Grants session-scoped external read-only directory/path roots approved via HITL.
/// Exempts ONLY the workspace-scope boundary for read-only inspection tools; NEVER
/// bypasses sensitive-file globs, `docker.sock`, `denied_paths`, or write guards.
pub fn grant_session_external_read_paths(
    session_id: &SessionId,
    paths: impl IntoIterator<Item = PathBuf>,
) {
    let Ok(mut guard) = external_read_paths_registry().write() else {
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

/// Lists all HITL-approved session external read-scope roots for `session_id`.
pub fn list_session_external_read_paths(session_id: &SessionId) -> Vec<PathBuf> {
    external_read_paths_registry()
        .read()
        .ok()
        .and_then(|g| g.get(session_id).map(|s| s.iter().cloned().collect()))
        .unwrap_or_default()
}

/// Grants session-wide read-only access to non-sensitive external paths for `session_id`
/// (e.g. operator selected "Allow all external reads for this session").
/// NEVER bypasses sensitive-file globs, `docker.sock`, `denied_paths`, or write guards.
pub fn grant_session_external_reads_all(session_id: &SessionId) {
    if let Ok(mut guard) = external_reads_all_registry().write() {
        guard.insert(session_id.clone());
    }
}

/// Returns `true` if operator granted session-wide non-sensitive external reads for `session_id`.
pub fn is_session_external_reads_all_granted(session_id: &SessionId) -> bool {
    external_reads_all_registry()
        .read()
        .ok()
        .is_some_and(|g| g.contains(session_id))
}

/// Sets whether the active scenario configuration enables non-sensitive external reads
/// for `session_id` without per-call prompts (kept separate from operator HITL grants so
/// scenario switches can toggle it dynamically without wiping operator grants).
pub fn set_session_scenario_external_reads(session_id: &SessionId, allow: bool) {
    if let Ok(mut guard) = scenario_external_reads_registry().write() {
        if allow {
            guard.insert(session_id.clone());
        } else {
            guard.remove(session_id);
        }
    }
}

/// Returns `true` when the active scenario configuration allows non-sensitive external reads.
pub fn is_session_scenario_external_reads_enabled(session_id: &SessionId) -> bool {
    scenario_external_reads_registry()
        .read()
        .ok()
        .is_some_and(|g| g.contains(session_id))
}

fn is_session_external_read_path_granted(session_id: &SessionId, candidate: &Path) -> bool {
    let Ok(guard) = external_read_paths_registry().read() else {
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

/// Returns `true` when `candidate` is allowed across the workspace read-scope boundary
/// for `session_id` via `@path` explicit grants, one-shot HITL read approval, directory
/// session read grants, or session-wide external read approval.
///
/// Callers MUST still enforce sensitive-file globs, `docker.sock`, `denied_paths`,
/// AI-ignore rules, and write-isolation checks separately.
pub fn is_external_read_scope_allowed(session_id: &SessionId, candidate: &Path) -> bool {
    is_session_read_granted(session_id, candidate)
        || is_session_external_reads_all_granted(session_id)
        || is_session_scenario_external_reads_enabled(session_id)
        || is_one_shot_read_approved(session_id, candidate)
        || is_session_external_read_path_granted(session_id, candidate)
}

/// Clears all explicit and external read grants for `session_id` (e.g. on `/new` or teardown).
pub fn clear_session_read_grants(session_id: &SessionId) {
    if let Ok(mut guard) = registry().write() {
        guard.remove(session_id);
    }
    if let Ok(mut guard) = external_read_paths_registry().write() {
        guard.remove(session_id);
    }
    if let Ok(mut guard) = external_reads_all_registry().write() {
        guard.remove(session_id);
    }
    if let Ok(mut guard) = scenario_external_reads_registry().write() {
        guard.remove(session_id);
    }
}
