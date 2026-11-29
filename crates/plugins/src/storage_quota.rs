use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Default total cap for historical `.qioqio/` logs & spill files (`5 GiB = 5 * 1024^3` bytes).
pub const DEFAULT_TOTAL_QUOTA_BYTES: u64 = 5_368_709_120;

/// Default cap for a single spills directory (`256 MiB = 256 * 1024^2` bytes).
pub const DEFAULT_SESSION_SPILLS_QUOTA_BYTES: u64 = 268_435_456;

/// Default eviction numerator (`1/5` = 20% oldest items).
pub const DEFAULT_EVICTION_NUMERATOR: usize = 1;

/// Default eviction denominator (`1/5` = 20% oldest items).
pub const DEFAULT_EVICTION_DENOMINATOR: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageQuotaConfig {
    pub total_quota_bytes: u64,
    pub session_spills_quota_bytes: u64,
    pub eviction_numerator: usize,
    pub eviction_denominator: usize,
}

impl Default for StorageQuotaConfig {
    fn default() -> Self {
        Self {
            total_quota_bytes: DEFAULT_TOTAL_QUOTA_BYTES,
            session_spills_quota_bytes: DEFAULT_SESSION_SPILLS_QUOTA_BYTES,
            eviction_numerator: DEFAULT_EVICTION_NUMERATOR,
            eviction_denominator: DEFAULT_EVICTION_DENOMINATOR,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StorageEvictionReport {
    pub scanned_bytes_before: u64,
    pub remaining_bytes_after: u64,
    pub evicted_count: usize,
    pub evicted_bytes: u64,
    pub evicted_paths: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
struct QuotaCandidate {
    path: PathBuf,
    is_dir: bool,
    size_bytes: u64,
    mtime: SystemTime,
}

fn sanitize_session_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect()
}

fn is_active_session_entry(entry_name: &str, active_session_id: Option<&str>) -> bool {
    let Some(sid) = active_session_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    entry_name == sid || entry_name == sanitize_session_segment(sid)
}

fn entry_stats_recursive(path: &Path) -> (u64, SystemTime) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (0, UNIX_EPOCH);
    };
    let own_mtime = meta.modified().unwrap_or(UNIX_EPOCH);
    if !meta.is_dir() {
        return (meta.len(), own_mtime);
    }

    let mut total = 0u64;
    let mut latest_child: Option<SystemTime> = None;
    let Ok(rd) = fs::read_dir(path) else {
        return (0, own_mtime);
    };
    for child in rd.flatten() {
        let (child_bytes, child_mtime) = entry_stats_recursive(&child.path());
        total = total.saturating_add(child_bytes);
        if latest_child.is_none_or(|prev| child_mtime > prev) {
            latest_child = Some(child_mtime);
        }
    }
    (total, latest_child.unwrap_or(own_mtime))
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<QuotaCandidate>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            collect_files_recursive(&p, out);
        } else if meta.is_file() {
            out.push(QuotaCandidate {
                path: p,
                is_dir: false,
                size_bytes: meta.len(),
                mtime: meta.modified().unwrap_or(UNIX_EPOCH),
            });
        }
    }
}

fn remove_candidate(cand: &QuotaCandidate) -> bool {
    if cand.is_dir {
        fs::remove_dir_all(&cand.path).is_ok()
    } else {
        fs::remove_file(&cand.path).is_ok()
    }
}

fn run_eviction(
    candidates: &mut [QuotaCandidate],
    total_bytes: u64,
    max_bytes: u64,
    num: usize,
    den: usize,
) -> (usize, u64, Vec<PathBuf>) {
    if total_bytes <= max_bytes || candidates.is_empty() {
        return (0, 0, Vec::new());
    }

    candidates.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.path.cmp(&b.path)));
    let n = num.max(1);
    let d = den.max(1);
    let min_batch = candidates.len().saturating_mul(n).div_ceil(d).max(1);

    let mut remaining = total_bytes;
    let mut evicted_count = 0usize;
    let mut evicted_bytes = 0u64;
    let mut evicted_paths = Vec::new();

    for cand in candidates.iter() {
        if evicted_count >= min_batch && remaining <= max_bytes {
            break;
        }
        if remove_candidate(cand) {
            remaining = remaining.saturating_sub(cand.size_bytes);
            evicted_bytes = evicted_bytes.saturating_add(cand.size_bytes);
            evicted_count = evicted_count.saturating_add(1);
            evicted_paths.push(cand.path.clone());
        }
    }

    (evicted_count, evicted_bytes, evicted_paths)
}

/// Deterministic quota check for a spills directory: when total file size exceeds `max_bytes`,
/// deletes at least `20%` (`1/5`) of oldest files by `mtime` until remaining bytes `<= max_bytes`.
pub fn enforce_spills_dir_quota(spills_dir: &Path, max_bytes: u64) -> StorageEvictionReport {
    if !spills_dir.is_dir() {
        return StorageEvictionReport::default();
    }
    let mut candidates = Vec::new();
    collect_files_recursive(spills_dir, &mut candidates);
    let total: u64 = candidates.iter().map(|c| c.size_bytes).sum();
    if total <= max_bytes {
        return StorageEvictionReport {
            scanned_bytes_before: total,
            remaining_bytes_after: total,
            evicted_count: 0,
            evicted_bytes: 0,
            evicted_paths: Vec::new(),
        };
    }

    let (evicted_count, evicted_bytes, evicted_paths) = run_eviction(
        &mut candidates,
        total,
        max_bytes,
        DEFAULT_EVICTION_NUMERATOR,
        DEFAULT_EVICTION_DENOMINATOR,
    );
    StorageEvictionReport {
        scanned_bytes_before: total,
        remaining_bytes_after: total.saturating_sub(evicted_bytes),
        evicted_count,
        evicted_bytes,
        evicted_paths,
    }
}

/// Deterministic quota check for `.qioqio/` historical storage (`sessions/`, `spills/`, `spill/`).
/// Preserves the current active session directory unconditionally while evicting oldest `1/5`
/// (`20%`) historical entries by ascending `mtime` whenever total usage exceeds `total_quota_bytes`.
pub fn enforce_local_storage_quota(
    qioqio_root: &Path,
    active_session_id: Option<&str>,
    config: &StorageQuotaConfig,
) -> StorageEvictionReport {
    if !qioqio_root.is_dir() {
        return StorageEvictionReport::default();
    }

    let mut total_evicted_count = 0usize;
    let mut total_evicted_bytes = 0u64;
    let mut total_evicted_paths = Vec::new();

    // 1. Per-spills cap on `.qioqio/spills` and active `.qioqio/spill/<session_id>`.
    let spills_dir = qioqio_root.join("spills");
    if spills_dir.is_dir() {
        let r = enforce_spills_dir_quota(&spills_dir, config.session_spills_quota_bytes);
        total_evicted_count = total_evicted_count.saturating_add(r.evicted_count);
        total_evicted_bytes = total_evicted_bytes.saturating_add(r.evicted_bytes);
        total_evicted_paths.extend(r.evicted_paths);
    }
    if let Some(sid) = active_session_id.map(str::trim).filter(|s| !s.is_empty()) {
        for cand_dir in [
            qioqio_root.join("spill").join(sid),
            qioqio_root
                .join("spill")
                .join(sanitize_session_segment(sid)),
        ] {
            if cand_dir.is_dir() {
                let r = enforce_spills_dir_quota(&cand_dir, config.session_spills_quota_bytes);
                total_evicted_count = total_evicted_count.saturating_add(r.evicted_count);
                total_evicted_bytes = total_evicted_bytes.saturating_add(r.evicted_bytes);
                total_evicted_paths.extend(r.evicted_paths);
            }
        }
    }

    // 2. Total `.qioqio/` historical storage check (`sessions/` + `spills/` + `spill/`).
    let mut total_bytes = 0u64;
    let mut candidates = Vec::new();

    for sub_name in ["sessions", "spill"] {
        let sub_dir = qioqio_root.join(sub_name);
        if let Ok(rd) = fs::read_dir(&sub_dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                let (size_bytes, mtime) = entry_stats_recursive(&path);
                total_bytes = total_bytes.saturating_add(size_bytes);
                if is_active_session_entry(&name_str, active_session_id) {
                    continue;
                }
                candidates.push(QuotaCandidate {
                    is_dir: path.is_dir(),
                    path,
                    size_bytes,
                    mtime,
                });
            }
        }
    }

    if spills_dir.is_dir() {
        let mut spill_files = Vec::new();
        collect_files_recursive(&spills_dir, &mut spill_files);
        for f in spill_files {
            total_bytes = total_bytes.saturating_add(f.size_bytes);
            candidates.push(f);
        }
    }

    let (evicted_count, evicted_bytes, evicted_paths) = run_eviction(
        &mut candidates,
        total_bytes,
        config.total_quota_bytes,
        config.eviction_numerator,
        config.eviction_denominator,
    );
    total_evicted_count = total_evicted_count.saturating_add(evicted_count);
    total_evicted_bytes = total_evicted_bytes.saturating_add(evicted_bytes);
    total_evicted_paths.extend(evicted_paths);

    StorageEvictionReport {
        scanned_bytes_before: total_bytes.saturating_add(r_before_delta(total_evicted_bytes, evicted_bytes)),
        remaining_bytes_after: total_bytes.saturating_sub(evicted_bytes),
        evicted_count: total_evicted_count,
        evicted_bytes: total_evicted_bytes,
        evicted_paths: total_evicted_paths,
    }
}

fn r_before_delta(total_evicted: u64, step2_evicted: u64) -> u64 {
    total_evicted.saturating_sub(step2_evicted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::time::Duration;
    use tempfile::TempDir;

    fn write_with_mtime(path: &Path, size: usize, secs_after_epoch: u64) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(path)
            .unwrap();
        f.write_all(&vec![b'x'; size]).unwrap();
        f.flush().unwrap();
        let ts = UNIX_EPOCH + Duration::from_secs(secs_after_epoch);
        File::open(path).unwrap().set_modified(ts).unwrap();
    }

    #[test]
    fn quota_evicts_oldest_twenty_percent_and_preserves_active_session() {
        let tmp = TempDir::new().unwrap();
        let qroot = tmp.path().join(".qioqio");

        // Protected active session with the VERY OLDEST mtime (t = 10s).
        write_with_mtime(&qroot.join("sessions/active-sess/events.jsonl"), 100, 10);

        // 10 historical items: 5 sessions (t = 100..=500) + 5 spill files (t = 600..=1000), 100 bytes each.
        // Total = 1100 bytes (100 active + 1000 historical); quota = 850 bytes.
        // Excess requires deleting oldest >=20% (2 items -> 900 left -> still >850 -> deletes 3rd -> 800 <= 850).
        for i in 1..=5u64 {
            write_with_mtime(
                &qroot.join(format!("sessions/old-sess-{i}/events.jsonl")),
                100,
                i * 100,
            );
        }
        for i in 1..=5u64 {
            write_with_mtime(
                &qroot.join(format!("spills/call-{i}.raw.log")),
                100,
                500 + i * 100,
            );
        }

        let cfg = StorageQuotaConfig {
            total_quota_bytes: 850,
            session_spills_quota_bytes: 10_000,
            eviction_numerator: 1,
            eviction_denominator: 5,
        };
        let report = enforce_local_storage_quota(&qroot, Some("active-sess"), &cfg);
        assert!(report.evicted_count >= 2, "must evict at least 20% oldest: {report:?}");
        assert!(report.remaining_bytes_after <= 850, "remaining must be <= quota: {report:?}");
        assert!(
            qroot.join("sessions/active-sess/events.jsonl").is_file(),
            "active session must never be evicted even when oldest"
        );
        assert!(!qroot.join("sessions/old-sess-1").exists());
        assert!(!qroot.join("sessions/old-sess-2").exists());
        assert!(qroot.join("spills/call-5.raw.log").is_file());
    }
}
