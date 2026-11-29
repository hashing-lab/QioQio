//! `$QIOQIO_HOME/skill_stats.json` win/loss ledger for the v0.7.0 skill-evolution loop.
//!
//! M02 records which skills were activated in a session; at turn end the controller drains
//! those activations and folds them into this book together with the final `verified`
//! verdict, the tool-error count, and the step count. The book is the only input the
//! `/curate` curator and its zero-token dirty-bit gate consume, so every mutation here is
//! deterministic and every write is atomic (temp file + rename).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use qioqio_plugins::m02_progressive_skills::SkillActivation;
use qioqio_profiles::schema::{CurateMode, EvolutionConfig};
use serde::{Deserialize, Serialize};

pub const SKILL_STATS_FILE: &str = "skill_stats.json";
pub const SKILL_STATS_SCHEMA_VERSION: u32 = 1;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Per-skill cumulative record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillStatEntry {
    pub uses: u64,
    pub verified_wins: u64,
    pub aborts: u64,
    pub total_steps: u64,
    pub created_at: String,
    pub last_used_at: String,
    pub mutations_since_last_curate: u64,
    pub sessions_since_last_curate: u64,
    pub last_curated_at: Option<String>,
    pub last_curated_event_seq: u64,
    /// Numeric mirrors of the RFC 3339 fields above (epoch milliseconds) for arithmetic.
    pub created_epoch_ms: u64,
    pub last_used_epoch_ms: u64,
    pub last_curated_epoch_ms: Option<u64>,
    /// Last observed `SKILL.md` SHA-256; a changed fingerprint counts as one mutation.
    pub content_sha256: String,
}

impl SkillStatEntry {
    fn new(now_ms: u64, content_sha256: &str) -> Self {
        Self {
            created_at: format_rfc3339_utc(now_ms),
            last_used_at: format_rfc3339_utc(now_ms),
            created_epoch_ms: now_ms,
            last_used_epoch_ms: now_ms,
            content_sha256: content_sha256.to_owned(),
            ..Self::default()
        }
    }

    /// `verified_wins / uses` (`None` when never used).
    pub fn win_rate(&self) -> Option<f64> {
        (self.uses > 0).then(|| self.verified_wins as f64 / self.uses as f64)
    }
}

/// The persisted ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillStatsBook {
    pub schema_version: u32,
    /// Monotonic counter advanced once per verified session that activated a skill.
    pub verified_event_seq: u64,
    /// Counter value at the last curation (dirty-bit twin of `verified_event_seq`).
    pub last_curated_event_seq: u64,
    pub last_curated_at: Option<String>,
    pub last_curated_epoch_ms: Option<u64>,
    pub skills: BTreeMap<String, SkillStatEntry>,
}

impl Default for SkillStatsBook {
    fn default() -> Self {
        Self {
            schema_version: SKILL_STATS_SCHEMA_VERSION,
            verified_event_seq: 0,
            last_curated_event_seq: 0,
            last_curated_at: None,
            last_curated_epoch_ms: None,
            skills: BTreeMap::new(),
        }
    }
}

/// Facts about one finished turn that touched at least one skill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnTelemetry {
    pub activations: Vec<SkillActivation>,
    pub verified: bool,
    pub steps: usize,
    pub now_ms: u64,
}

impl SkillStatsBook {
    pub fn stats_path(qioqio_home: &Path) -> PathBuf {
        qioqio_home.join(SKILL_STATS_FILE)
    }

    /// Loads the ledger; a missing file yields an empty book. A corrupt file is moved aside
    /// to `skill_stats.json.corrupt` (never silently overwritten) before starting fresh.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(anyhow!("read {}: {e}", path.display())),
        };
        match serde_json::from_str::<SkillStatsBook>(&raw) {
            Ok(mut book) => {
                book.schema_version = SKILL_STATS_SCHEMA_VERSION;
                Ok(book)
            }
            Err(err) => {
                let quarantine = path.with_extension("json.corrupt");
                let _ = std::fs::rename(path, &quarantine);
                tracing::warn!(path = %path.display(), error = %err, "quarantined corrupt skill_stats.json");
                Ok(Self::default())
            }
        }
    }

    /// Atomic write: serialize to `<path>.tmp` in the same directory, then rename.
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(&tmp, json.as_bytes())
            .with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("rename to {}", path.display()))?;
        Ok(())
    }

    /// Folds a finished turn into the ledger. No-op when no skill was activated.
    pub fn record_turn(&mut self, telemetry: &TurnTelemetry) {
        if telemetry.activations.is_empty() {
            return;
        }
        let now_text = format_rfc3339_utc(telemetry.now_ms);
        for act in &telemetry.activations {
            let entry = self
                .skills
                .entry(act.skill_name.clone())
                .or_insert_with(|| SkillStatEntry::new(telemetry.now_ms, &act.content_sha256));
            entry.uses = entry.uses.saturating_add(1);
            if telemetry.verified {
                entry.verified_wins = entry.verified_wins.saturating_add(1);
            } else {
                entry.aborts = entry.aborts.saturating_add(1);
            }
            entry.total_steps = entry.total_steps.saturating_add(telemetry.steps as u64);
            entry.last_used_at = now_text.clone();
            entry.last_used_epoch_ms = telemetry.now_ms;
            entry.sessions_since_last_curate = entry.sessions_since_last_curate.saturating_add(1);
            if !act.content_sha256.is_empty() && act.content_sha256 != entry.content_sha256 {
                entry.mutations_since_last_curate = entry.mutations_since_last_curate.saturating_add(1);
                entry.content_sha256 = act.content_sha256.clone();
            }
        }
        if telemetry.verified {
            self.verified_event_seq = self.verified_event_seq.saturating_add(1);
        }
    }

    /// Explicit mutation (a `/distill` create or patch wrote the skill).
    pub fn record_mutation(&mut self, skill: &str, now_ms: u64) {
        let entry = self
            .skills
            .entry(skill.to_owned())
            .or_insert_with(|| SkillStatEntry::new(now_ms, ""));
        entry.mutations_since_last_curate = entry.mutations_since_last_curate.saturating_add(1);
    }

    /// Marks the reviewed skills as curated at `now_ms`, resetting their delta counters.
    pub fn mark_curated<'a>(&mut self, skills: impl IntoIterator<Item = &'a str>, now_ms: u64) {
        for name in skills {
            if let Some(entry) = self.skills.get_mut(name) {
                entry.mutations_since_last_curate = 0;
                entry.sessions_since_last_curate = 0;
                entry.last_curated_at = Some(format_rfc3339_utc(now_ms));
                entry.last_curated_epoch_ms = Some(now_ms);
                entry.last_curated_event_seq = self.verified_event_seq;
            }
        }
        self.last_curated_at = Some(format_rfc3339_utc(now_ms));
        self.last_curated_epoch_ms = Some(now_ms);
        self.last_curated_event_seq = self.verified_event_seq;
    }

    pub fn remove_skills<'a>(&mut self, skills: impl IntoIterator<Item = &'a str>) {
        for name in skills {
            self.skills.remove(name);
        }
    }

    /// True when anything happened since the last curation that the curator should look at.
    pub fn is_dirty(&self) -> bool {
        self.verified_event_seq > self.last_curated_event_seq
            || self
                .skills
                .values()
                .any(|e| e.mutations_since_last_curate > 0)
    }
}

/// Outcome of the zero-token dual-threshold gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CurateGate {
    /// Nothing to do; carries the short-circuit reason for tests and logs.
    Clean(&'static str),
    /// Curation is due for the listed `(skill, mutations, sessions)` triggers.
    Due(Vec<(String, u64, u64)>),
}

/// Dirty-bit + dual-threshold gate. Pure and allocation-light so the idle check costs no
/// model tokens: a clean ledger short-circuits before any threshold is evaluated.
pub fn evaluate_curate_gate(book: &SkillStatsBook, cfg: &EvolutionConfig, now_ms: u64) -> CurateGate {
    if cfg.auto_curate_mode == CurateMode::Off {
        return CurateGate::Clean("auto_curate_mode=off");
    }
    if !book.is_dirty() {
        return CurateGate::Clean("no new verified sessions since last curation");
    }
    if let Some(last) = book.last_curated_epoch_ms {
        let elapsed = now_ms.saturating_sub(last);
        if elapsed < cfg.curate_cooldown().as_millis() as u64 {
            return CurateGate::Clean("cooldown");
        }
    }
    let mut triggers = Vec::new();
    for (name, entry) in &book.skills {
        if entry.mutations_since_last_curate >= cfg.curate_min_skill_mutations as u64
            || entry.sessions_since_last_curate >= cfg.curate_min_sessions_delta as u64
        {
            triggers.push((
                name.clone(),
                entry.mutations_since_last_curate,
                entry.sessions_since_last_curate,
            ));
        }
    }
    if triggers.is_empty() {
        CurateGate::Clean("below dual threshold")
    } else {
        CurateGate::Due(triggers)
    }
}

pub fn now_epoch_ms() -> u64 {
    epoch_ms_from(SystemTime::now())
}

pub fn epoch_ms_from(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Age in whole days of an epoch-ms timestamp relative to `now_ms` (`None` when unset/0).
pub fn age_days(epoch_ms: u64, now_ms: u64) -> Option<u64> {
    (epoch_ms > 0).then(|| now_ms.saturating_sub(epoch_ms) / DAY_MS)
}

/// Dependency-free RFC 3339 UTC formatter (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub fn format_rfc3339_utc(epoch_ms: u64) -> String {
    let secs = epoch_ms / 1000;
    let millis = epoch_ms % 1000;
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX);
    let sod = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// Compact UTC stamp for archive directories (`YYYYMMDD-HHMMSS`).
pub fn format_compact_stamp_utc(epoch_ms: u64) -> String {
    let secs = epoch_ms / 1000;
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX);
    let sod = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}", sod / 3600, (sod % 3600) / 60, sod % 60)
}

/// Howard Hinnant's `civil_from_days` (days since 1970-01-01 → proleptic Gregorian date).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}
