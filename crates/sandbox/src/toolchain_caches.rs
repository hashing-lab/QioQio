//! Denylist path builders for the default `guard` sandbox mode, plus the process-wide
//! session write-grant registry used by HITL escalation ("Allow for this session") to
//! relax a live `LocalProcessProvider` policy.
//!
//! The historical toolchain-cache allowlist enumeration (`.cargo`, `.npm`, `.svm`, …)
//! is gone: `guard` mode allows ordinary reads/writes and network by default, so any
//! known or future toolchain works untouched with zero allowlist misses.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// System directories that stay write-denied in `guard` mode (macOS additionally
/// denies `/System`). Reads are never blocked.
pub const GUARD_SYSTEM_DENY_WRITE_DIRS: &[&str] = &["/etc", "/usr", "/bin", "/sbin"];

/// Workspace credential-file patterns that stay **read-shadowed** (bound to
/// `/dev/null`) in `guard` mode so shell pipelines (`base64 .env`) cannot leak them
/// into transcripts. Scoped to the workspace scan only — home directories stay fully
/// readable so `git push/fetch`, `ssh` and `scp` keep working.
pub const GUARD_READ_SHADOW_PATTERNS: &[&str] = &[
    ".env",
    ".env.*",
    "*.pem",
    "*.key",
    "id_rsa*",
    "id_ed25519*",
    "id_ecdsa*",
];

/// Materializes [`GUARD_READ_SHADOW_PATTERNS`] as relative glob paths for the
/// workspace scanner (`collect_denied_files`).
pub fn guard_read_shadow_patterns() -> Vec<PathBuf> {
    GUARD_READ_SHADOW_PATTERNS.iter().map(PathBuf::from).collect()
}

/// The narrow OS-level deny-write blacklist for `guard` mode: credential stores
/// (writes only — reads stay open so `git push/fetch`, `ssh`, `scp` and package
/// managers work untouched), persistence-injection points, guardrail files and system
/// directories. Everything else in the world stays writable.
pub fn guard_deny_write_paths(home: &Path, workspace: &Path) -> Vec<PathBuf> {
    let mut paths = vec![
        home.join(".ssh"),
        home.join(".aws"),
        home.join(".gnupg"),
        home.join(".kube"),
        home.join(".oh").join("credentials.toml"),
        home.join(".qioqio").join("credentials.toml"),
        home.join(".qioqio").join("credentials"),
        home.join(".bashrc"),
        home.join(".zshrc"),
        home.join(".profile"),
        workspace.join(".git").join("hooks"),
        workspace.join(".envrc"),
        workspace.join(".aiignore"),
    ];
    if let Some(qh) = std::env::var_os("QIOQIO_HOME").filter(|s| !s.is_empty()) {
        let qh = PathBuf::from(qh);
        paths.push(qh.join("credentials.toml"));
        paths.push(qh.join("credentials"));
    }
    if cfg!(target_os = "macos") {
        paths.push(home.join("Library").join("Keychains"));
    }
    paths.extend(GUARD_SYSTEM_DENY_WRITE_DIRS.iter().map(PathBuf::from));
    if cfg!(target_os = "macos") {
        paths.push(PathBuf::from("/System"));
    }
    paths
}

/// High-risk credential paths that stay hard deny-read in every non-off mode.
/// `qioqio_home` covers `$QIOQIO_HOME/credentials*` (and the `~/.oh` legacy home).
pub fn credential_deny_read_paths(home: &Path, qioqio_home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![
        home.join(".ssh"),
        home.join(".aws"),
        home.join(".gnupg"),
        home.join(".kube"),
        home.join(".config").join("gcloud"),
        home.join(".docker").join("config.json"),
        home.join(".oh").join("credentials.toml"),
    ];
    // macOS keychain databases and browser cookie stores are credential material too.
    if cfg!(target_os = "macos") {
        paths.push(home.join("Library").join("Keychains"));
        paths.push(home.join("Library").join("Application Support").join("Google").join("Chrome"));
    }
    if let Some(qh) = qioqio_home {
        paths.push(qh.join("credentials.toml"));
        paths.push(qh.join("credentials"));
    }
    paths
}

/// Persistence-poisoning injection points that are write-protected (HITL-escalated) in
/// `guard` mode. These are write-only guards: reading them stays allowed. System
/// directories mirror [`GUARD_SYSTEM_DENY_WRITE_DIRS`] at the app layer too.
pub fn poisoning_protected_write_paths(home: &Path, workspace: &Path) -> Vec<PathBuf> {
    let mut paths = vec![
        home.join(".cargo").join("bin"),
        home.join(".local").join("bin"),
        workspace.join(".git").join("hooks"),
        workspace.join(".git").join("config"),
        home.join(".bashrc"),
        home.join(".zshrc"),
        home.join(".profile"),
        workspace.join(".envrc"),
        workspace.join(".aiignore"),
    ];
    paths.extend(GUARD_SYSTEM_DENY_WRITE_DIRS.iter().map(PathBuf::from));
    if cfg!(target_os = "macos") {
        paths.push(PathBuf::from("/System"));
    }
    paths
}

// ---------------------------------------------------------------------------
// Session write grants (HITL escalation backend)
// ---------------------------------------------------------------------------

/// Process-wide registry: `handle_id -> granted roots`. `LocalProcessProvider::exec`
/// consults it so a HITL "allow" decision extends the live OS policy without touching
/// the frozen `SandboxProvider`/`SandboxHandle` contracts in `crates/core`.
fn session_grants() -> &'static RwLock<BTreeMap<String, BTreeSet<PathBuf>>> {
    static GRANTS: std::sync::OnceLock<RwLock<BTreeMap<String, BTreeSet<PathBuf>>>> =
        std::sync::OnceLock::new();
    GRANTS.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Grants `root` (canonicalized when it exists) for the remainder of the session bound to
/// `handle_id`. Returns the canonical path actually recorded.
pub fn grant_session_root(handle_id: &str, root: &Path) -> PathBuf {
    let canon = canonicalize_existing_or_nearest(root);
    if let Ok(mut guard) = session_grants().write() {
        guard
            .entry(handle_id.to_owned())
            .or_default()
            .insert(canon.clone());
    }
    canon
}

/// Revokes a previously granted root (used by allow-once escalation after the call).
pub fn revoke_session_root(handle_id: &str, root: &Path) {
    let canon = canonicalize_existing_or_nearest(root);
    if let Ok(mut guard) = session_grants().write()
        && let Some(set) = guard.get_mut(handle_id)
    {
        set.remove(&canon);
    }
}

/// Snapshot of the granted roots for `handle_id` (empty when none).
pub fn lookup_session_roots(handle_id: &str) -> Vec<PathBuf> {
    session_grants()
        .read()
        .ok()
        .and_then(|guard| guard.get(handle_id).cloned())
        .map(|set| set.into_iter().collect())
        .unwrap_or_default()
}

/// Clears all grants for `handle_id` (sandbox teardown / mode switch).
pub fn clear_session_roots(handle_id: &str) {
    if let Ok(mut guard) = session_grants().write() {
        guard.remove(handle_id);
    }
}

fn canonicalize_existing_or_nearest(path: &Path) -> PathBuf {
    crate::local::canonicalize_with_nonexistent_tail(path)
        .unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod guard_denylist_tests {
    use super::*;

    #[test]
    fn guard_deny_write_list_is_narrow_and_spec_exact() {
        let home = std::env::temp_dir().join("qioqio_guard_dl_home");
        let ws = std::env::temp_dir().join("qioqio_guard_dl_ws");
        let _ = std::fs::create_dir_all(&home);
        let _ = std::fs::create_dir_all(&ws);
        let deny = guard_deny_write_paths(&home, &ws);

        // Every spec'd high-risk target is deny-write.
        for required in [
            home.join(".ssh"),
            home.join(".aws"),
            home.join(".gnupg"),
            home.join(".kube"),
            home.join(".bashrc"),
            ws.join(".git/hooks"),
            ws.join(".envrc"),
            ws.join(".aiignore"),
        ] {
            assert!(deny.contains(&required), "missing {required:?}");
        }
        for sys in GUARD_SYSTEM_DENY_WRITE_DIRS {
            assert!(deny.contains(&PathBuf::from(sys)), "missing {sys}");
        }
        assert_eq!(
            deny.contains(&PathBuf::from("/System")),
            cfg!(target_os = "macos"),
            "/System is macOS-only"
        );
        assert!(
            deny.contains(&home.join("Library/Keychains")) == cfg!(target_os = "macos"),
            "Keychains deny is macOS-only"
        );

        // Zero false positives: undeclared tool caches and $TMPDIR are never listed,
        // and no deny entry covers the workspace root itself (ordinary files stay
        // writable; only .git/hooks, .envrc and .aiignore are pinned).
        for undeclared in [
            home.join(".bun-custom-cache"),
            home.join(".cargo"),
            home.join(".rustup"),
            home.join(".npm"),
            std::env::temp_dir(),
        ] {
            assert!(
                !deny.iter().any(|d| undeclared.starts_with(d)),
                "undeclared cache {undeclared:?} must not be deny-listed"
            );
        }
        assert!(
            !deny.iter().any(|d| ws.starts_with(d)),
            "workspace root itself must stay writable"
        );

        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn guard_read_shadow_patterns_cover_credential_files_only() {
        let patterns = guard_read_shadow_patterns();
        for required in [".env", ".env.*", "*.pem", "*.key", "id_rsa*", "id_ed25519*"] {
            assert!(patterns.contains(&PathBuf::from(required)), "missing {required}");
        }
    }
}
