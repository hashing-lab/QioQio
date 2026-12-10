//! Carries write-scope grants through file tools and M10 path checks:
//! - Task-local exact-file grants from M06/HITL one-shot approval (`with_approved_write_scope`)
//! - Session-scoped configured writable roots (e.g. `/tmp` from profile `sandbox.writable_paths`)

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use qioqio_core::SessionId;

tokio::task_local! {
    static APPROVED_WRITES: (SessionId, Vec<PathBuf>);
}

fn writable_roots_registry() -> &'static RwLock<BTreeMap<SessionId, BTreeSet<PathBuf>>> {
    static ROOTS: OnceLock<RwLock<BTreeMap<SessionId, BTreeSet<PathBuf>>>> = OnceLock::new();
    ROOTS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

pub async fn with_approved_write_scope<F: Future>(
    session_id: &SessionId,
    paths: Vec<PathBuf>,
    run: F,
) -> F::Output {
    APPROVED_WRITES
        .scope((session_id.clone(), paths), run)
        .await
}

pub fn is_write_approved(session_id: &SessionId, canonical_path: &Path) -> bool {
    APPROVED_WRITES
        .try_with(|(owner, paths)| {
            owner == session_id && paths.iter().any(|path| canonical_path == path)
        })
        .unwrap_or(false)
}

/// Grants session-scoped writable directory roots (such as `/tmp` declared in
/// `sandbox.writable_paths`), storing both raw and canonical paths so symlinked
/// temp directories (e.g. macOS `/tmp` -> `/private/tmp`) match cleanly.
pub fn grant_session_writable_roots(
    session_id: &SessionId,
    paths: impl IntoIterator<Item = PathBuf>,
) {
    let Ok(mut guard) = writable_roots_registry().write() else {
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

/// Returns `true` when `canonical_path` resides inside a writable root granted
/// for `session_id`.
pub fn is_session_writable_root_granted(session_id: &SessionId, canonical_path: &Path) -> bool {
    let Ok(guard) = writable_roots_registry().read() else {
        return false;
    };
    let Some(set) = guard.get(session_id) else {
        return false;
    };
    if set.is_empty() {
        return false;
    }
    set.iter().any(|root| canonical_path.starts_with(root))
}

/// Lists all currently active session-scoped writable roots for `session_id`.
pub fn list_session_writable_roots(session_id: &SessionId) -> Vec<PathBuf> {
    writable_roots_registry()
        .read()
        .ok()
        .and_then(|g| g.get(session_id).map(|s| s.iter().cloned().collect()))
        .unwrap_or_default()
}

/// Clears all session-scoped writable root grants on session teardown.
pub fn clear_session_writable_roots(session_id: &SessionId) {
    if let Ok(mut guard) = writable_roots_registry().write() {
        guard.remove(session_id);
    }
}
