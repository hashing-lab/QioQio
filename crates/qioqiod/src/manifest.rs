//! Durable hosted-session manifest (`$QIOQIO_HOME/run/qioqiod-sessions.manifest.json`)
//! for cross-restart `qioqiod` session recovery.
//!
//! Intentionally stores ONLY structural metadata — zero API keys, daemon auth tokens,
//! webhook bearer tokens, or environment variables.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use qioqio_daemon::serde::{Deserialize, Serialize};
use qioqio_daemon::serde_json;

/// Schema version for [`HostedSessionManifest`].
pub const HOSTED_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Persisted lifecycle state of a hosted session in `qioqiod`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "qioqio_daemon::serde", rename_all = "snake_case")]
pub enum PersistedSessionLifecycleState {
    #[default]
    Active,
    Paused,
    Suspended,
    Completed,
    Failed,
    Cancelled,
    ConflictSkipped,
}

impl PersistedSessionLifecycleState {
    #[must_use]
    pub const fn is_recoverable(self) -> bool {
        matches!(self, Self::Active | Self::Paused | Self::Suspended)
    }
}

/// Structural metadata for a single persisted hosted session (zero plaintext secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "qioqio_daemon::serde")]
pub struct HostedSessionManifestEntry {
    pub session_id: String,
    pub workdir: String,
    pub session_dir: String,
    pub canonical_events_log: String,
    pub profile_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipc_target_hint: Option<String>,
    pub lifecycle_state: PersistedSessionLifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_head_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_mission_id: Option<String>,
    pub updated_at_ms: u64,
}

/// Durable manifest file atomically persisted by `qioqiod` for restart recovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "qioqio_daemon::serde")]
pub struct HostedSessionManifest {
    pub schema_version: u32,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub sessions: Vec<HostedSessionManifestEntry>,
}

impl Default for HostedSessionManifest {
    fn default() -> Self {
        Self {
            schema_version: HOSTED_MANIFEST_SCHEMA_VERSION,
            updated_at_ms: now_ms(),
            sessions: Vec::new(),
        }
    }
}

impl HostedSessionManifest {
    /// Upserts a session entry by `session_id` and updates `updated_at_ms`.
    pub fn upsert(&mut self, entry: HostedSessionManifestEntry) {
        self.updated_at_ms = now_ms();
        if let Some(existing) = self
            .sessions
            .iter_mut()
            .find(|e| e.session_id == entry.session_id)
        {
            *existing = entry;
        } else {
            self.sessions.push(entry);
        }
    }

    /// Removes a session entry by `session_id`, returning `true` if removed.
    pub fn remove(&mut self, session_id: &str) -> bool {
        let before = self.sessions.len();
        self.sessions.retain(|e| e.session_id != session_id);
        if self.sessions.len() != before {
            self.updated_at_ms = now_ms();
            true
        } else {
            false
        }
    }

    /// Reads and parses a manifest file from `path`.
    pub fn read_from_path(path: &Path) -> std::io::Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        serde_json::from_str(&raw)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    }

    /// Atomically persists the manifest via temp file + `fsync` + `0600` perms + `rename`.
    pub fn write_atomic(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let encoded = serde_json::to_vec_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;

        static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_name = format!(
            ".{}.tmp.{}.{seq}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("qioqiod-sessions.manifest.json"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)?;
            file.write_all(&encoded)?;
            file.flush()?;
            file.sync_all()?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
        }

        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }

        #[cfg(unix)]
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
            && let Ok(dir) = File::open(parent)
        {
            let _ = dir.sync_all();
        }

        Ok(())
    }
}

/// Resolves the default durable hosted-session manifest path:
/// `$QIOQIO_HOME/run/qioqiod-sessions.manifest.json` -> `$HOME/.qioqio/run/...` -> temp dir.
#[must_use]
pub fn default_session_manifest_path(qioqio_home: Option<&str>, home: Option<&str>) -> PathBuf {
    let base = if let Some(dir) = qioqio_home.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(dir)
    } else if let Some(dir) = home.map(str::trim).filter(|s| !s.is_empty()) {
        PathBuf::from(dir).join(".qioqio")
    } else {
        std::env::temp_dir().join("qioqio")
    };
    base.join("run").join("qioqiod-sessions.manifest.json")
}

/// Derives a sibling manifest path next to `session_registry_path` when explicit override is unset.
#[must_use]
pub fn derive_manifest_path_from_registry(registry_path: &Path) -> PathBuf {
    registry_path.with_file_name("qioqiod-sessions.manifest.json")
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
