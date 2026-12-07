use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};

/// Metadata written inside a session's persistent OS lock file while exclusive write
/// ownership is held. Because the underlying OS lock is automatically released on process
/// exit or `SIGKILL`, stale metadata never blocks subsequent acquisition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOwnerInfo {
    pub pid: u32,
    pub owner_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipc_endpoint: Option<String>,
    #[serde(default)]
    pub ipc_requires_auth: bool,
    pub acquired_at: DateTime<Utc>,
}

impl SessionOwnerInfo {
    #[must_use]
    pub fn current(owner_kind: impl Into<String>, session_id: Option<&str>) -> Self {
        Self {
            pid: std::process::id(),
            owner_kind: owner_kind.into(),
            session_id: session_id.map(str::to_owned),
            ipc_endpoint: None,
            ipc_requires_auth: false,
            acquired_at: Utc::now(),
        }
    }

    #[must_use]
    pub fn with_ipc(mut self, endpoint: impl Into<String>, requires_auth: bool) -> Self {
        self.ipc_endpoint = Some(endpoint.into());
        self.ipc_requires_auth = requires_auth;
        self
    }
}

/// Structured details returned when another writer already holds exclusive ownership of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionLockConflict {
    pub lock_path: PathBuf,
    pub owner: Option<SessionOwnerInfo>,
}

impl SessionLockConflict {
    #[must_use]
    pub fn into_core_error(self) -> CoreError {
        match self.owner {
            Some(owner) => {
                let ipc_note = owner
                    .ipc_endpoint
                    .as_deref()
                    .map(|ep| format!(", ipc={ep}"))
                    .unwrap_or_default();
                CoreError::Conflict(format!(
                    "session is currently locked by {} (pid={}{ipc_note}); lock={}",
                    owner.owner_kind,
                    owner.pid,
                    self.lock_path.display()
                ))
            }
            None => CoreError::Conflict(format!(
                "session is currently locked by another active writer; lock={}",
                self.lock_path.display()
            )),
        }
    }
}

static PROCESS_HELD_LOCKS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

fn held_locks() -> &'static Mutex<HashSet<PathBuf>> {
    PROCESS_HELD_LOCKS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Resolves the single authoritative canonical filesystem path for an event log file.
///
/// - Resolves directory and file symlinks (including dangling file symlinks whose target has not
///   yet been created).
/// - Creates missing parent directories only when `create_parent_if_missing` is `true`, preserving
///   strictly non-mutating semantics for read-only callers.
pub fn canonical_event_log_path(
    log_path: &Path,
    create_parent_if_missing: bool,
) -> CoreResult<PathBuf> {
    let mut current = log_path.to_path_buf();
    for _ in 0..16 {
        if current.exists() {
            return Ok(std::fs::canonicalize(&current)?);
        }
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&current)?;
                current = if target.is_absolute() {
                    target
                } else {
                    current
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."))
                        .join(target)
                };
            }
            _ => break,
        }
    }
    let parent = current
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if create_parent_if_missing {
        std::fs::create_dir_all(parent)?;
    }
    let canonical_parent = if parent.exists() {
        std::fs::canonicalize(parent)?
    } else {
        parent.to_path_buf()
    };
    let name = current.file_name().ok_or_else(|| {
        CoreError::EventLog(format!(
            "invalid event log path without filename: {}",
            log_path.display()
        ))
    })?;
    Ok(canonical_parent.join(name))
}

/// Resolves the canonical, alias-immune lock file path for an event log (`<canonical_log>.lock`).
///
/// Resolves symlinks on both parent directory and existing/dangling target file so path aliases
/// (`.`, `..`, symlinked directories, or symlinked `events.jsonl`) always share the exact same
/// lock inode.
pub fn canonical_lock_path(log_path: &Path) -> CoreResult<PathBuf> {
    let canonical_log = canonical_event_log_path(log_path, true)?;
    let mut os: OsString = canonical_log.into_os_string();
    os.push(".lock");
    Ok(PathBuf::from(os))
}

fn read_owner_info_from_path(lock_path: &Path) -> Option<SessionOwnerInfo> {
    let mut file = File::open(lock_path).ok()?;
    let mut raw = String::new();
    file.read_to_string(&mut raw).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<SessionOwnerInfo>(trimmed).ok()
}

fn write_owner_info_locked(file: &mut File, info: &SessionOwnerInfo) -> CoreResult<()> {
    let payload = serde_json::to_vec(info)?;
    file.seek(SeekFrom::Start(0))?;
    file.set_len(0)?;
    file.write_all(&payload)?;
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

/// Cross-process + intra-process exclusive write lock for a session's persistent event log.
///
/// Never unlinks `<log>.lock` on drop so concurrent processes always contend on the exact same
/// inode; the OS automatically releases the lock on process exit or `SIGKILL`.
pub struct SessionWriteLock {
    lock_path: PathBuf,
    file: Mutex<Option<File>>,
}

impl std::fmt::Debug for SessionWriteLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionWriteLock")
            .field("lock_path", &self.lock_path)
            .field("held", &self.is_held())
            .finish()
    }
}

impl SessionWriteLock {
    /// Non-blocking exclusive lock acquisition returning structured conflict details on contention.
    pub fn try_acquire_detailed(
        log_path: &Path,
        owner: SessionOwnerInfo,
    ) -> Result<Self, Result<SessionLockConflict, CoreError>> {
        let lock_path = canonical_lock_path(log_path).map_err(Err)?;
        {
            let mut held = held_locks()
                .lock()
                .map_err(|_| Err(CoreError::InvalidState("session lock table poisoned".to_owned())))?;
            if held.contains(&lock_path) {
                let current_owner = read_owner_info_from_path(&lock_path);
                return Err(Ok(SessionLockConflict {
                    lock_path,
                    owner: current_owner,
                }));
            }
            held.insert(lock_path.clone());
        }

        let open_res = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path);
        let mut file = match open_res {
            Ok(f) => f,
            Err(err) => {
                if let Ok(mut held) = held_locks().lock() {
                    held.remove(&lock_path);
                }
                return Err(Err(CoreError::Io(err)));
            }
        };

        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                if let Ok(mut held) = held_locks().lock() {
                    held.remove(&lock_path);
                }
                let current_owner = read_owner_info_from_path(&lock_path);
                return Err(Ok(SessionLockConflict {
                    lock_path,
                    owner: current_owner,
                }));
            }
            Err(TryLockError::Error(err)) => {
                if let Ok(mut held) = held_locks().lock() {
                    held.remove(&lock_path);
                }
                return Err(Err(CoreError::Io(err)));
            }
        }

        if let Err(err) = write_owner_info_locked(&mut file, &owner) {
            let _ = file.unlock();
            if let Ok(mut held) = held_locks().lock() {
                held.remove(&lock_path);
            }
            return Err(Err(err));
        }

        Ok(Self {
            lock_path,
            file: Mutex::new(Some(file)),
        })
    }

    /// Non-blocking exclusive lock acquisition converting conflicts into `CoreError::Conflict`.
    pub fn try_acquire(log_path: &Path, owner: SessionOwnerInfo) -> CoreResult<Self> {
        match Self::try_acquire_detailed(log_path, owner) {
            Ok(lock) => Ok(lock),
            Err(Ok(conflict)) => Err(conflict.into_core_error()),
            Err(Err(err)) => Err(err),
        }
    }

    /// Returns `true` while this lock handle still holds exclusive ownership.
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.file.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    /// Updates the owner metadata stored inside the currently locked file (e.g. after a daemon
    /// binds its local IPC endpoint).
    pub fn update_owner_info(&self, owner: &SessionOwnerInfo) -> CoreResult<()> {
        let mut guard = self
            .file
            .lock()
            .map_err(|_| CoreError::InvalidState("session lock file mutex poisoned".to_owned()))?;
        let Some(file) = guard.as_mut() else {
            return Err(CoreError::InvalidState(format!(
                "session lock '{}' has already been released",
                self.lock_path.display()
            )));
        };
        write_owner_info_locked(file, owner)
    }

    /// Explicitly releases the OS lock and process-local ownership entry (idempotent).
    pub fn release(&self) {
        let taken = self.file.lock().ok().and_then(|mut g| g.take());
        if let Some(mut file) = taken {
            let _ = file.seek(SeekFrom::Start(0));
            let _ = file.set_len(0);
            let _ = file.flush();
            let _ = file.unlock();
            if let Ok(mut held) = held_locks().lock() {
                held.remove(&self.lock_path);
            }
        }
    }

    #[must_use]
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}

impl Drop for SessionWriteLock {
    fn drop(&mut self) {
        self.release();
    }
}

/// Probes whether `log_path` is currently locked by another active owner and returns its metadata.
/// Does not unlink or modify the lock file.
#[must_use]
pub fn probe_active_session_owner(log_path: &Path) -> Option<SessionOwnerInfo> {
    let canonical_log = canonical_event_log_path(log_path, false).ok()?;
    let mut os: OsString = canonical_log.into_os_string();
    os.push(".lock");
    let lock_path = PathBuf::from(os);
    if !lock_path.exists() {
        return None;
    }
    if let Ok(held) = held_locks().lock()
        && held.contains(&lock_path)
    {
        return read_owner_info_from_path(&lock_path);
    }
    let file = OpenOptions::new().read(true).write(true).open(&lock_path).ok()?;
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            None
        }
        Err(TryLockError::WouldBlock) => read_owner_info_from_path(&lock_path),
        Err(TryLockError::Error(_)) => None,
    }
}
