//! Cross-session memory of learned per-model output ceilings (`learned_model_limits.json`).
//!
//! The file is a small JSON document keyed by `"{endpoint_hash}:{model_id}"`. Every mutation
//! is merged with the on-disk state (another session may have written in the meantime) and
//! published through write-temp-then-rename, so a crash can never leave a half-written cache
//! behind. Entries older than the TTL are ignored on read and pruned on the next write.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::warn;

/// File name of the learned-limits cache inside the user cache directory.
pub const LEARNED_LIMITS_FILE: &str = "learned_model_limits.json";
const SCHEMA_VERSION: u32 = 1;

/// What taught us the currently cached ceiling (the names are the on-disk spelling).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LearnSource {
    /// The server spelled out its limit in a `400` body.
    #[serde(rename = "http_400_declared")]
    Http400Declared,
    /// The server rejected a value without naming a limit and halving found an accepted one.
    #[serde(rename = "http_400_halve")]
    Http400Halve,
    /// A response ended with `FinishReason::Length`, so the model allows more than we asked.
    #[serde(rename = "length_raise")]
    LengthRaise,
    /// An omitted-cap request ended with `FinishReason::Length`; switch to explicit probing.
    #[serde(rename = "length_promoted")]
    LengthPromoted,
    /// A `400 context_length_exceeded` revealed the input window.
    #[serde(rename = "context_length_400")]
    ContextLength400,
}

/// One learned `(endpoint, model)` record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedEntry {
    /// Output cap to request by default.
    pub max_output_tokens: u32,
    /// Inclusive upper bound the server is known to reject above; `None` = not confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_cap: Option<u32>,
    /// Total input window in tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Unix seconds of the last learning event; drives the TTL.
    pub learned_at: u64,
    pub source: LearnSource,
    /// Human-readable endpoint hint for debugging (never contains credentials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    schema_version: u32,
    #[serde(default)]
    entries: BTreeMap<String, LearnedEntry>,
}

fn system_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// In-memory table of learned ceilings, optionally mirrored to `learned_model_limits.json`.
#[derive(Debug)]
pub struct LearnedLimitCache {
    entries: HashMap<String, LearnedEntry>,
    path: Option<PathBuf>,
    ttl: Duration,
    now: fn() -> u64,
    tmp_seq: AtomicU64,
}

impl LearnedLimitCache {
    /// Cache that never touches the filesystem.
    pub fn in_memory(ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            path: None,
            ttl,
            now: system_unix_secs,
            tmp_seq: AtomicU64::new(0),
        }
    }

    /// Cache mirrored to [`LEARNED_LIMITS_FILE`] under `dir`, pre-loaded from disk.
    pub fn open(dir: &Path, ttl: Duration) -> Self {
        let path = dir.join(LEARNED_LIMITS_FILE);
        let entries = Self::load(&path, ttl, system_unix_secs);
        Self {
            entries,
            path: Some(path),
            ttl,
            now: system_unix_secs,
            tmp_seq: AtomicU64::new(0),
        }
    }

    /// Injects a wall clock (unix seconds) for deterministic TTL tests.
    pub fn with_clock(mut self, now: fn() -> u64) -> Self {
        self.now = now;
        self
    }

    /// Starts mirroring to [`LEARNED_LIMITS_FILE`] under `dir`, merging whatever is on disk.
    /// Returns `false` when the cache is already mirrored somewhere else.
    pub fn enable_persistence(&mut self, dir: &Path) -> bool {
        if self.path.is_some() {
            return false;
        }
        let path = dir.join(LEARNED_LIMITS_FILE);
        for (key, entry) in Self::load(&path, self.ttl, self.now) {
            self.entries.entry(key).or_insert(entry);
        }
        self.path = Some(path);
        true
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Current wall clock in unix seconds (the injected clock in tests).
    pub fn now(&self) -> u64 {
        (self.now)()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn is_fresh(&self, entry: &LearnedEntry, now: u64) -> bool {
        entry.max_output_tokens > 0 && now.saturating_sub(entry.learned_at) <= self.ttl.as_secs()
    }

    /// Returns the unexpired record for `key`.
    pub fn get(&self, key: &str) -> Option<LearnedEntry> {
        let now = (self.now)();
        self.entries
            .get(key)
            .filter(|e| self.is_fresh(e, now))
            .cloned()
    }

    /// Rewrites the record for `key` through `edit` (`None` in = no usable record) and
    /// publishes the change. Returns `false` when the record did not change or the
    /// atomic write failed; the in-memory table is authoritative either way.
    pub fn update(
        &mut self,
        key: &str,
        edit: impl FnOnce(Option<LearnedEntry>) -> Option<LearnedEntry>,
    ) -> bool {
        let current = self.get(key);
        let Some(next) = edit(current) else {
            return false;
        };
        let changed = self.entries.get(key) != Some(&next);
        if !changed {
            return false;
        }
        self.entries.insert(key.to_owned(), next);
        if self.path.is_some() && let Err(err) = self.persist() {
            warn!("learned_model_limits.json update failed (keeping in-memory value): {err}");
            return false;
        }
        true
    }

    fn load(path: &Path, ttl: Duration, now: fn() -> u64) -> HashMap<String, LearnedEntry> {
        let Ok(raw) = fs::read_to_string(path) else {
            return HashMap::new();
        };
        let Ok(file) = serde_json::from_str::<CacheFile>(&raw) else {
            warn!(
                "ignoring unreadable learned-limits cache at {}",
                path.display()
            );
            return HashMap::new();
        };
        if file.schema_version != SCHEMA_VERSION {
            warn!(
                "ignoring learned-limits cache with unsupported schema_version {} at {}",
                file.schema_version,
                path.display()
            );
            return HashMap::new();
        }
        let now = now();
        file.entries
            .into_iter()
            .filter(|(_, e)| e.max_output_tokens > 0 && now.saturating_sub(e.learned_at) <= ttl.as_secs())
            .collect()
    }

    /// Merges our records over the on-disk ones (newest `learned_at` wins per key) and
    /// swaps the result in atomically.
    fn persist(&self) -> io::Result<()> {
        let path = self
            .path
            .as_deref()
            .expect("persist is only called on a mirrored cache");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let now = (self.now)();
        let mut merged = Self::load(path, self.ttl, self.now);
        for (key, entry) in &self.entries {
            if !self.is_fresh(entry, now) {
                continue;
            }
            match merged.get(key) {
                Some(existing) if existing.learned_at > entry.learned_at => {}
                _ => {
                    merged.insert(key.clone(), entry.clone());
                }
            }
        }
        merged.retain(|_, e| now.saturating_sub(e.learned_at) <= self.ttl.as_secs());

        let file = CacheFile {
            schema_version: SCHEMA_VERSION,
            entries: merged.into_iter().collect(),
        };
        let tmp = path.with_extension(format!(
            "json.{}{}.tmp",
            std::process::id(),
            self.tmp_seq.fetch_add(1, Ordering::Relaxed)
        ));
        let write = || -> io::Result<()> {
            let mut handle = fs::File::create(&tmp)?;
            io::Write::write_all(&mut handle, serde_json::to_string_pretty(&file)?.as_bytes())?;
            handle.sync_all()?;
            fs::rename(&tmp, path)
        };
        if let Err(err) = write() {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    fn entry(ceiling: u32, learned_at: u64) -> LearnedEntry {
        LearnedEntry {
            max_output_tokens: ceiling,
            hard_cap: None,
            context_window: None,
            learned_at,
            source: LearnSource::Http400Declared,
            endpoint: None,
        }
    }

    /// A record learned `secs_ago` seconds ago.
    fn learned(ceiling: u32, secs_ago: u64) -> LearnedEntry {
        entry(ceiling, system_unix_secs().saturating_sub(secs_ago))
    }

    #[test]
    fn in_memory_cache_tracks_records_without_touching_disk() {
        let mut cache = LearnedLimitCache::in_memory(Duration::from_secs(DAY));
        assert!(cache.update("k", |_| Some(learned(8, 0))));
        assert_eq!(cache.get("k").map(|e| e.max_output_tokens), Some(8));
        // Re-writing an identical record is a no-op.
        let snapshot = cache.get("k").expect("record");
        assert!(!cache.update("k", |_| Some(snapshot)));
        assert!(cache.path().is_none());
    }

    #[test]
    fn ttl_expires_stale_records_on_read_and_prunes_them_on_next_write() {
        thread_local! {
            static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(10_000) };
        }
        fn clock() -> u64 {
            NOW.with(std::cell::Cell::get)
        }
        fn advance(secs: u64) {
            NOW.with(|c| c.set(c.get() + secs));
        }

        let mut cache =
            LearnedLimitCache::in_memory(Duration::from_secs(30 * DAY)).with_clock(clock);
        cache.update("old", |_| Some(entry(4096, clock())));
        advance(30 * DAY + 1);
        assert!(cache.get("old").is_none(), "entry older than 30 days is ignored");
        cache.update("new", |_| Some(entry(8192, clock())));
        assert!(cache.get("new").is_some());
        assert!(cache.get("old").is_none());
    }

    #[test]
    fn file_cache_reloads_across_instances_and_merges_concurrent_writers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut first = LearnedLimitCache::open(dir.path(), Duration::from_secs(30 * DAY));
        first.update("a:model", |_| Some(learned(12288, 0)));

        // A second instance (another session) loads what the first one learned.
        let mut second = LearnedLimitCache::open(dir.path(), Duration::from_secs(30 * DAY));
        assert_eq!(
            second.get("a:model").map(|e| e.max_output_tokens),
            Some(12288)
        );

        // The second instance learns a different model, then a third reader sees both:
        // writes are merged over whatever is already on disk, never clobbering it.
        second.update("b:model", |_| Some(learned(8192, 0)));
        let third = LearnedLimitCache::open(dir.path(), Duration::from_secs(30 * DAY));
        assert_eq!(third.get("a:model").map(|e| e.max_output_tokens), Some(12288));
        assert_eq!(third.get("b:model").map(|e| e.max_output_tokens), Some(8192));

        // A newer on-disk record wins over an older in-memory one for the same key.
        first.update("b:model", |_| Some(learned(4096, 60)));
        let fourth = LearnedLimitCache::open(dir.path(), Duration::from_secs(30 * DAY));
        assert_eq!(fourth.get("b:model").map(|e| e.max_output_tokens), Some(8192));

        // Expired records are dropped from the file on the next write.
        second.update("stale:model", |_| Some(learned(64, 31 * DAY)));
        assert!(second.update("c:model", |_| Some(learned(2048, 0))));
        assert!(LearnedLimitCache::open(dir.path(), Duration::from_secs(30 * DAY))
            .get("stale:model")
            .is_none());

        // No temporary files are left behind by the atomic swap.
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .expect("readdir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec![LEARNED_LIMITS_FILE.to_owned()]);
    }

    #[test]
    fn corrupt_or_foreign_schema_files_are_ignored_without_panicking() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(LEARNED_LIMITS_FILE), "{not json").expect("write");
        let mut cache = LearnedLimitCache::open(dir.path(), Duration::from_secs(30 * DAY));
        assert!(cache.is_empty());
        cache.update("k", |_| Some(learned(8, 0)));
        assert_eq!(cache.get("k").map(|e| e.max_output_tokens), Some(8));

        std::fs::write(
            dir.path().join(LEARNED_LIMITS_FILE),
            r#"{"schema_version": 99, "entries": {}}"#,
        )
        .expect("write");
        assert!(LearnedLimitCache::open(dir.path(), Duration::from_secs(30 * DAY)).is_empty());
    }

    #[test]
    fn enable_persistence_mirrors_an_in_memory_cache_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut on_disk = LearnedLimitCache::open(dir.path(), Duration::from_secs(30 * DAY));
        on_disk.update("x", |_| Some(learned(64, 5)));

        let mut cache = LearnedLimitCache::in_memory(Duration::from_secs(30 * DAY));
        cache.update("y", |_| Some(learned(32, 6)));
        assert!(cache.enable_persistence(dir.path()));
        assert_eq!(cache.get("x").map(|e| e.max_output_tokens), Some(64));
        assert_eq!(cache.get("y").map(|e| e.max_output_tokens), Some(32));
        assert!(dir.path().join(LEARNED_LIMITS_FILE).is_file());
        // Already mirrored: a second directory is refused so the location stays stable.
        assert!(!cache.enable_persistence(dir.path()));
    }
}
