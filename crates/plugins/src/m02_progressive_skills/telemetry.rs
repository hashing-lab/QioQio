//! Per-session `skill_load` activation ledger backing the v0.7.0 skill telemetry.
//!
//! Every successful `skill_load` records *one* activation per `(session, skill)` with the
//! `SKILL.md` content fingerprint, builtin/pinned protection flags, and a load counter.
//! The interactive controller drains a session's activations at turn end to update
//! `$QIOQIO_HOME/skill_stats.json`; nothing here touches the filesystem ledger itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use qioqio_core::SessionId;

use super::sha256::sha256_hex;

/// One rendered Push Imprint activation recorded for observability and offline replay audits.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImprintFireRecord {
    pub imprint_id: String,
    pub skill_name: String,
    pub step: usize,
    pub trigger_detail: String,
}

/// One activated skill inside one session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillActivation {
    pub skill_name: String,
    /// Lowercase hex SHA-256 of the `SKILL.md` bytes at activation time.
    pub content_sha256: String,
    pub is_builtin: bool,
    pub pinned: bool,
    pub skill_md_path: PathBuf,
    /// Number of `skill_load` calls (body or appendix) for this skill in the session.
    pub loads: usize,
}

/// Protection facts the CLI needs to decide whether a skill may be patched or curated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillProtection {
    pub skill_name: String,
    pub skill_md_path: PathBuf,
    pub skill_dir: PathBuf,
    pub is_builtin: bool,
    pub pinned: bool,
    pub content_sha256: String,
}

impl SkillProtection {
    /// Physical read-only lock: builtin skills and `pinned: true` skills are never
    /// modified, patched, merged away, or archived.
    pub fn is_read_only(&self) -> bool {
        self.is_builtin || self.pinned
    }
}

#[derive(Debug, Default)]
struct LedgerInner {
    builtin_roots: Vec<PathBuf>,
    sessions: BTreeMap<SessionId, BTreeMap<String, SkillActivation>>,
    imprint_fires: BTreeMap<SessionId, Vec<ImprintFireRecord>>,
}

/// Thread-safe activation ledger shared between `ProgressiveSkillsPlugin` and `SkillLoadTool`.
#[derive(Debug, Default)]
pub struct SkillActivationLedger {
    inner: Mutex<LedgerInner>,
}

impl SkillActivationLedger {
    pub fn set_builtin_roots(&self, roots: Vec<PathBuf>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.builtin_roots = roots;
        }
    }

    pub fn builtin_roots(&self) -> Vec<PathBuf> {
        self.inner
            .lock()
            .map(|g| g.builtin_roots.clone())
            .unwrap_or_default()
    }

    /// True when `path` lives under one of the builtin skill roots. Both sides are
    /// canonicalized (falling back to the raw path when the entry does not exist yet),
    /// so symlinked copies of builtin skills are recognised as builtin too.
    pub fn is_builtin_path(&self, path: &Path) -> bool {
        let roots = self.builtin_roots();
        if roots.is_empty() {
            return false;
        }
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        roots.iter().any(|root| {
            let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            canon.starts_with(&canon_root)
        })
    }

    /// Records (or bumps) an activation. The first successful load fixes the fingerprint;
    /// later loads in the same session only increment `loads`, so a mid-session patch is
    /// never double-counted as two activations.
    pub fn record(&self, session_id: &SessionId, mut activation: SkillActivation) {
        activation.is_builtin = activation.is_builtin || self.is_builtin_path(&activation.skill_md_path);
        if let Ok(mut guard) = self.inner.lock() {
            let slot = guard
                .sessions
                .entry(session_id.clone())
                .or_default()
                .entry(activation.skill_name.clone());
            match slot {
                std::collections::btree_map::Entry::Occupied(mut occ) => {
                    occ.get_mut().loads = occ.get_mut().loads.saturating_add(1);
                }
                std::collections::btree_map::Entry::Vacant(vac) => {
                    vac.insert(activation);
                }
            }
        }
    }

    /// Snapshot of a session's activations sorted by skill name (empty when none).
    pub fn session_activations(&self, session_id: &SessionId) -> Vec<SkillActivation> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.sessions.get(session_id).map(|m| m.values().cloned().collect()))
            .unwrap_or_default()
    }

    /// Removes and returns a session's activations (turn-end telemetry drain).
    pub fn take_session_activations(&self, session_id: &SessionId) -> Vec<SkillActivation> {
        self.inner
            .lock()
            .ok()
            .and_then(|mut g| g.sessions.remove(session_id))
            .map(|m| m.into_values().collect())
            .unwrap_or_default()
    }

    /// Records a rendered Push Imprint firing for `session_id`.
    pub fn record_imprint_fire(&self, session_id: &SessionId, record: ImprintFireRecord) {
        if let Ok(mut guard) = self.inner.lock() {
            let log = guard.imprint_fires.entry(session_id.clone()).or_default();
            if log.len() < 512 {
                log.push(record);
            }
        }
    }

    /// Snapshot of recorded Push Imprint fires for `session_id`.
    pub fn session_imprint_fires(&self, session_id: &SessionId) -> Vec<ImprintFireRecord> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.imprint_fires.get(session_id).cloned())
            .unwrap_or_default()
    }

    pub fn forget_session(&self, session_id: &SessionId) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.sessions.remove(session_id);
            guard.imprint_fires.remove(session_id);
        }
    }
}

/// Fingerprint of on-disk `SKILL.md` bytes (`None` when the file cannot be read).
pub fn fingerprint_skill_md(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|bytes| sha256_hex(&bytes))
}
