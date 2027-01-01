//! Remote Desktop session artifact inspection and mutation handlers:
//! - Blackboard read & structured CRUD (`blackboard.sqlite` / `blackboard.jsonl`)
//! - Session log & call-trace reads (`events.jsonl`, `llm_trace.jsonl`, `todos.json`)
//! - Session rewind (`qioqio-harness tree --rollback`) & L2 compaction (`qioqio-harness compact`)
//! - Remote OpenFact Fact Cloud snapshot / detail / revise (`qioqio-facts`)

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Utc};
use qioqio_core::{AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, IntentClaim};
use qioqio_daemon::{
    DaemonError, DaemonResult, OutboundRedactor, RemoteBlackboardOp, RemoteDesktopSessionInfo,
    RemotePath, RemoteSessionFileKind,
};
use qioqio_facts::{FactStore, ReviseFactRequest};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use crate::session_host::{find_harness_binary, resolve_remote_desktop_session_dir};
use crate::workspace::expand_remote_path;

/// Hard upper bound for a single `ReadSessionFile` response (8 MiB).
pub const MAX_SESSION_FILE_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_SESSION_FILE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum JsonlRecord {
    Write {
        entry: BlackboardEntry,
        ts: DateTime<Utc>,
    },
    Delete {
        key: String,
        author: AgentId,
        ts: DateTime<Utc>,
    },
    ClaimIntent {
        claim: IntentClaim,
        ts: DateTime<Utc>,
    },
    ReleaseIntent {
        key: String,
        owner: AgentId,
        ts: DateTime<Utc>,
    },
}

/// Resolves the remote host's OpenFact Fact Cloud directory (`QIOQIO_FACTS_DIR`,
/// `$QIOQIO_HOME/facts`, or `~/.qioqio/facts`).
#[must_use]
pub fn resolve_remote_facts_dir() -> PathBuf {
    if let Ok(raw) = std::env::var("QIOQIO_FACTS_DIR")
        && !raw.trim().is_empty()
    {
        return PathBuf::from(raw.trim());
    }
    let home_base = std::env::var("QIOQIO_HOME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .ok()
                .map(|h| PathBuf::from(h.trim()).join(".qioqio"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("qioqio"));
    home_base.join("facts")
}

/// Resolves an existing Blackboard store in the same priority order as Desktop local mode:
/// `<session_dir>/blackboard.sqlite` -> `<session_dir>/blackboard.jsonl` ->
/// `<workdir>/.qioqio/blackboard.sqlite` -> `<workdir>/.qioqio/blackboard.jsonl`.
fn resolve_existing_blackboard_store(
    workdir: Option<&Path>,
    session_dir: &Path,
) -> Option<(&'static str, PathBuf)> {
    let candidates: Vec<(&'static str, PathBuf)> = {
        let mut out = vec![
            ("sqlite_wal", session_dir.join("blackboard.sqlite")),
            (
                "sqlite_wal",
                session_dir.join("blackboard").join("blackboard.sqlite"),
            ),
            ("jsonl_git", session_dir.join("blackboard.jsonl")),
        ];
        if let Some(wd) = workdir {
            out.push(("sqlite_wal", wd.join(".qioqio").join("blackboard.sqlite")));
            out.push(("jsonl_git", wd.join(".qioqio").join("blackboard.jsonl")));
        }
        out
    };
    candidates.into_iter().find(|(_, p)| p.is_file())
}

/// Probes remote session paths and artifact presence for `thread_id`.
#[must_use]
pub fn desktop_session_info(
    thread_id: &str,
    workdir: Option<&RemotePath>,
) -> RemoteDesktopSessionInfo {
    let session_dir = resolve_remote_desktop_session_dir(thread_id);
    let wd_path = workdir.map(expand_remote_path);
    let facts_dir = resolve_remote_facts_dir();
    let blackboard_path =
        resolve_existing_blackboard_store(wd_path.as_deref(), &session_dir)
            .map(|(_, p)| RemotePath::from(p.display().to_string()));
    RemoteDesktopSessionInfo {
        has_events: session_dir.join("events.jsonl").is_file(),
        has_llm_trace: session_dir.join("llm_trace.jsonl").is_file(),
        has_facts_db: facts_dir.join("facts.db").is_file(),
        session_dir: RemotePath::from(session_dir.display().to_string()),
        facts_dir: RemotePath::from(facts_dir.display().to_string()),
        blackboard_path,
    }
}

/// Structured result returned by [`read_blackboard`].
#[derive(Clone, Debug)]
pub struct RemoteBlackboardReadResult {
    pub store_path: Option<RemotePath>,
    pub backend: String,
    pub entries: Vec<BlackboardEntry>,
    pub intents: Vec<IntentClaim>,
}

/// Reads all active Blackboard entries and intent claims for `thread_id` on the remote host.
pub fn read_blackboard(
    thread_id: &str,
    workdir: Option<&RemotePath>,
) -> DaemonResult<RemoteBlackboardReadResult> {
    let session_dir = resolve_remote_desktop_session_dir(thread_id);
    let wd_path = workdir.map(expand_remote_path);
    let Some((backend, path)) =
        resolve_existing_blackboard_store(wd_path.as_deref(), &session_dir)
    else {
        return Ok(RemoteBlackboardReadResult {
            store_path: None,
            backend: "none".to_owned(),
            entries: Vec::new(),
            intents: Vec::new(),
        });
    };

    let (entries, intents) = if backend == "sqlite_wal" {
        read_sqlite_blackboard(&path)?
    } else {
        read_jsonl_blackboard(&path)?
    };
    Ok(RemoteBlackboardReadResult {
        store_path: Some(RemotePath::from(path.display().to_string())),
        backend: backend.to_owned(),
        entries,
        intents,
    })
}

/// Applies a structured Blackboard mutation (`Write` / `Delete` / `MoveLayer` / `ReleaseIntent`)
/// to the remote thread's active store (creating `<session_dir>/blackboard.jsonl` on first write).
pub fn mutate_blackboard(
    thread_id: &str,
    workdir: Option<&RemotePath>,
    op: RemoteBlackboardOp,
) -> DaemonResult<(RemotePath, Option<u64>, bool)> {
    let session_dir = resolve_remote_desktop_session_dir(thread_id);
    let wd_path = workdir.map(expand_remote_path);
    let (backend, path) = resolve_existing_blackboard_store(wd_path.as_deref(), &session_dir)
        .unwrap_or_else(|| ("jsonl_git", session_dir.join("blackboard.jsonl")));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let (version, removed) = if backend == "sqlite_wal" {
        mutate_sqlite_blackboard(&path, op)?
    } else {
        mutate_jsonl_blackboard(&path, op)?
    };
    Ok((
        RemotePath::from(path.display().to_string()),
        version,
        removed,
    ))
}

fn parse_layer_str(raw: &str) -> BlackboardLayer {
    match raw.trim().to_ascii_lowercase().as_str() {
        "core" => BlackboardLayer::Core,
        "archive" => BlackboardLayer::Archive,
        _ => BlackboardLayer::Working,
    }
}

fn layer_to_str(layer: BlackboardLayer) -> (&'static str, i64) {
    match layer {
        BlackboardLayer::Core => ("core", 0),
        BlackboardLayer::Working => ("working", 1),
        BlackboardLayer::Archive => ("archive", 2),
    }
}

fn parse_kind_str(raw: &str) -> BlackboardEntryKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "fact" => BlackboardEntryKind::Fact,
        "intent" => BlackboardEntryKind::Intent,
        "hint" => BlackboardEntryKind::Hint,
        _ => BlackboardEntryKind::Finding,
    }
}

fn kind_to_str(kind: BlackboardEntryKind) -> &'static str {
    match kind {
        BlackboardEntryKind::Fact => "fact",
        BlackboardEntryKind::Intent => "intent",
        BlackboardEntryKind::Hint => "hint",
        BlackboardEntryKind::Finding => "finding",
    }
}

fn read_jsonl_blackboard(path: &Path) -> DaemonResult<(Vec<BlackboardEntry>, Vec<IntentClaim>)> {
    let raw = fs::read_to_string(path)?;
    let mut entries: BTreeMap<String, BlackboardEntry> = BTreeMap::new();
    let mut intents: BTreeMap<String, IntentClaim> = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<JsonlRecord>(trimmed) {
            match rec {
                JsonlRecord::Write { mut entry, .. } => {
                    if entry.version == 0 {
                        entry.version = entries
                            .get(&entry.key)
                            .map_or(1, |prev| prev.version.saturating_add(1));
                    }
                    entries.insert(entry.key.clone(), entry);
                }
                JsonlRecord::Delete { key, .. } => {
                    entries.remove(&key);
                }
                JsonlRecord::ClaimIntent { claim, .. } => {
                    intents.insert(claim.key.clone(), claim);
                }
                JsonlRecord::ReleaseIntent { key, .. } => {
                    intents.remove(&key);
                }
            }
            continue;
        }
        // Fallback for legacy flat JSONL note lines.
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && let Some(key) = val.get("key").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            let author = val
                .get("author")
                .or_else(|| val.get("owner"))
                .and_then(Value::as_str)
                .unwrap_or("shared");
            let layer = val
                .get("layer")
                .or_else(|| val.get("status"))
                .and_then(Value::as_str)
                .map_or(BlackboardLayer::Working, parse_layer_str);
            let kind = val
                .get("kind")
                .and_then(Value::as_str)
                .map_or(BlackboardEntryKind::Finding, parse_kind_str);
            let value = val
                .get("value")
                .or_else(|| val.get("content"))
                .cloned()
                .unwrap_or(Value::Null);
            let updated_at = val
                .get("updated_at")
                .or_else(|| val.get("ts"))
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map_or_else(Utc::now, |dt| dt.with_timezone(&Utc));
            let next_ver = entries.get(key).map_or(1, |prev| prev.version.saturating_add(1));
            entries.insert(
                key.to_owned(),
                BlackboardEntry {
                    key: key.to_owned(),
                    layer,
                    kind,
                    value,
                    author: AgentId::from_string(author.to_owned()),
                    updated_at,
                    version: next_ver,
                },
            );
        }
    }
    Ok((entries.into_values().collect(), intents.into_values().collect()))
}

fn mutate_jsonl_blackboard(path: &Path, op: RemoteBlackboardOp) -> DaemonResult<(Option<u64>, bool)> {
    let mut lock_os = path.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_path = PathBuf::from(lock_os);
    let _lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    #[cfg(unix)]
    let _ = _lock_file.lock();

    let (entries_vec, intents_vec) = if path.is_file() {
        read_jsonl_blackboard(path)?
    } else {
        (Vec::new(), Vec::new())
    };
    let entries: BTreeMap<String, BlackboardEntry> = entries_vec
        .into_iter()
        .map(|e| (e.key.clone(), e))
        .collect();
    let intents: BTreeMap<String, IntentClaim> = intents_vec
        .into_iter()
        .map(|c| (c.key.clone(), c))
        .collect();

    let now = Utc::now();
    let (record, version, removed) = match op {
        RemoteBlackboardOp::Write {
            key,
            layer,
            kind,
            value,
            author,
        } => {
            let next_ver = entries.get(&key).map_or(1, |e| e.version.saturating_add(1));
            let entry = BlackboardEntry {
                key,
                layer,
                kind,
                value,
                author: AgentId::from_string(author),
                updated_at: now,
                version: next_ver,
            };
            (JsonlRecord::Write { entry, ts: now }, Some(next_ver), false)
        }
        RemoteBlackboardOp::Delete { key, author } => {
            let existed = entries.contains_key(&key);
            if !existed {
                return Ok((None, false));
            }
            (
                JsonlRecord::Delete {
                    key,
                    author: AgentId::from_string(author),
                    ts: now,
                },
                None,
                true,
            )
        }
        RemoteBlackboardOp::MoveLayer { key, layer, author } => {
            let Some(prev) = entries.get(&key) else {
                return Err(DaemonError::InvalidTarget(format!(
                    "blackboard key '{key}' not found"
                )));
            };
            let next_ver = prev.version.saturating_add(1);
            let mut moved = prev.clone();
            moved.layer = layer;
            moved.author = AgentId::from_string(author);
            moved.updated_at = now;
            moved.version = next_ver;
            (
                JsonlRecord::Write {
                    entry: moved,
                    ts: now,
                },
                Some(next_ver),
                false,
            )
        }
        RemoteBlackboardOp::ReleaseIntent { key, author } => {
            let existed = intents.contains_key(&key);
            if !existed {
                return Ok((None, false));
            }
            (
                JsonlRecord::ReleaseIntent {
                    key,
                    owner: AgentId::from_string(author),
                    ts: now,
                },
                None,
                true,
            )
        }
    };

    let mut line = serde_json::to_vec(&record)?;
    line.push(b'\n');
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&line)?;
    file.flush()?;
    Ok((version, removed))
}

fn read_sqlite_blackboard(path: &Path) -> DaemonResult<(Vec<BlackboardEntry>, Vec<IntentClaim>)> {
    let conn = Connection::open(path)
        .map_err(|e| DaemonError::Backend(format!("open sqlite blackboard: {e}")))?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));

    let mut entries = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT key, layer, kind, value_json, author, updated_at, version
         FROM bb_entries
         ORDER BY layer_rank ASC, updated_at_micros DESC, key ASC",
    ) {
        let rows = stmt
            .query_map([], |row| {
                let key: String = row.get(0)?;
                let layer_s: String = row.get(1)?;
                let kind_s: String = row.get(2)?;
                let value_s: String = row.get(3)?;
                let author_s: String = row.get(4)?;
                let updated_s: String = row.get(5)?;
                let version: i64 = row.get(6)?;
                Ok((key, layer_s, kind_s, value_s, author_s, updated_s, version))
            })
            .map_err(|e| DaemonError::Backend(format!("query bb_entries: {e}")))?;
        for row in rows.flatten() {
            let (key, layer_s, kind_s, value_s, author_s, updated_s, version) = row;
            let value = serde_json::from_str::<Value>(&value_s).unwrap_or(Value::String(value_s));
            let updated_at = DateTime::parse_from_rfc3339(&updated_s)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            entries.push(BlackboardEntry {
                key,
                layer: parse_layer_str(&layer_s),
                kind: parse_kind_str(&kind_s),
                value,
                author: AgentId::from_string(author_s),
                updated_at,
                version: u64::try_from(version.max(0)).unwrap_or(0),
            });
        }
    }

    let mut intents = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT key, owner, acquired_at, lease_secs, note FROM bb_intents ORDER BY key ASC",
    ) {
        let rows = stmt
            .query_map([], |row| {
                let key: String = row.get(0)?;
                let owner: String = row.get(1)?;
                let acq: String = row.get(2)?;
                let lease: i64 = row.get(3)?;
                let note: Option<String> = row.get(4)?;
                Ok((key, owner, acq, lease, note))
            })
            .map_err(|e| DaemonError::Backend(format!("query bb_intents: {e}")))?;
        for row in rows.flatten() {
            let (key, owner, acq, lease, note) = row;
            let acquired_at = DateTime::parse_from_rfc3339(&acq)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            intents.push(IntentClaim {
                key,
                owner: AgentId::from_string(owner),
                acquired_at,
                lease_secs: u64::try_from(lease.max(0)).unwrap_or(0),
                note,
            });
        }
    }

    Ok((entries, intents))
}

fn mutate_sqlite_blackboard(
    path: &Path,
    op: RemoteBlackboardOp,
) -> DaemonResult<(Option<u64>, bool)> {
    let mut conn = Connection::open(path)
        .map_err(|e| DaemonError::Backend(format!("open sqlite blackboard: {e}")))?;
    let _ = conn.busy_timeout(Duration::from_millis(5000));
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| DaemonError::Backend(format!("begin sqlite tx: {e}")))?;
    let now = Utc::now();
    let now_s = now.to_rfc3339();
    let now_us = now.timestamp_micros();

    let result = match op {
        RemoteBlackboardOp::Write {
            key,
            layer,
            kind,
            value,
            author,
        } => {
            let prev: Option<i64> = tx
                .query_row("SELECT version FROM bb_entries WHERE key = ?1", [&key], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(|e| DaemonError::Backend(e.to_string()))?;
            let next_ver = prev.map_or(1, |v| v.saturating_add(1));
            let (layer_s, layer_rank) = layer_to_str(layer);
            let value_json = serde_json::to_string(&value)?;
            tx.execute(
                "INSERT INTO bb_entries (key, layer, layer_rank, kind, value_json, author, updated_at, updated_at_micros, version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(key) DO UPDATE SET
                    layer = excluded.layer,
                    layer_rank = excluded.layer_rank,
                    kind = excluded.kind,
                    value_json = excluded.value_json,
                    author = excluded.author,
                    updated_at = excluded.updated_at,
                    updated_at_micros = excluded.updated_at_micros,
                    version = excluded.version",
                params![
                    key,
                    layer_s,
                    layer_rank,
                    kind_to_str(kind),
                    value_json,
                    author,
                    now_s,
                    now_us,
                    next_ver
                ],
            )
            .map_err(|e| DaemonError::Backend(e.to_string()))?;
            (Some(u64::try_from(next_ver.max(0)).unwrap_or(1)), false)
        }
        RemoteBlackboardOp::Delete { key, .. } => {
            let rows = tx
                .execute("DELETE FROM bb_entries WHERE key = ?1", [&key])
                .map_err(|e| DaemonError::Backend(e.to_string()))?;
            (None, rows > 0)
        }
        RemoteBlackboardOp::MoveLayer { key, layer, author } => {
            let prev: Option<i64> = tx
                .query_row("SELECT version FROM bb_entries WHERE key = ?1", [&key], |r| {
                    r.get(0)
                })
                .optional()
                .map_err(|e| DaemonError::Backend(e.to_string()))?;
            let Some(prev_ver) = prev else {
                return Err(DaemonError::InvalidTarget(format!(
                    "blackboard key '{key}' not found"
                )));
            };
            let next_ver = prev_ver.saturating_add(1);
            let (layer_s, layer_rank) = layer_to_str(layer);
            tx.execute(
                "UPDATE bb_entries SET layer = ?1, layer_rank = ?2, author = ?3, updated_at = ?4, updated_at_micros = ?5, version = ?6 WHERE key = ?7",
                params![layer_s, layer_rank, author, now_s, now_us, next_ver, key],
            )
            .map_err(|e| DaemonError::Backend(e.to_string()))?;
            (Some(u64::try_from(next_ver.max(0)).unwrap_or(1)), false)
        }
        RemoteBlackboardOp::ReleaseIntent { key, .. } => {
            let rows = tx
                .execute("DELETE FROM bb_intents WHERE key = ?1", [&key])
                .map_err(|e| DaemonError::Backend(e.to_string()))?;
            (None, rows > 0)
        }
    };
    tx.commit()
        .map_err(|e| DaemonError::Backend(format!("commit sqlite tx: {e}")))?;
    Ok(result)
}

/// Reads a bounded, newline-aligned tail (or full content when smaller than `tail_bytes`) of a
/// remote Desktop session artifact (`events.jsonl`, `llm_trace.jsonl`, or `todos.json`).
pub fn read_session_file(
    thread_id: &str,
    file: RemoteSessionFileKind,
    tail_bytes: Option<usize>,
    redactor: &dyn OutboundRedactor,
) -> DaemonResult<(RemotePath, String, bool, u64)> {
    let session_dir = resolve_remote_desktop_session_dir(thread_id);
    let filename = match file {
        RemoteSessionFileKind::EventsJsonl => "events.jsonl",
        RemoteSessionFileKind::LlmTraceJsonl => "llm_trace.jsonl",
        RemoteSessionFileKind::TodosJson => "todos.json",
    };
    read_session_file_at(&session_dir.join(filename), file, tail_bytes, redactor)
}

fn read_session_file_at(
    path: &Path,
    file: RemoteSessionFileKind,
    tail_bytes: Option<usize>,
    redactor: &dyn OutboundRedactor,
) -> DaemonResult<(RemotePath, String, bool, u64)> {
    if !path.is_file() {
        return Ok((
            RemotePath::from(path.display().to_string()),
            String::new(),
            false,
            0,
        ));
    }
    let meta = fs::metadata(path)?;
    let total_bytes = meta.len();
    let cap = tail_bytes
        .unwrap_or(DEFAULT_SESSION_FILE_BYTES)
        .clamp(4096, MAX_SESSION_FILE_BYTES);

    let mut fh = File::open(path)?;
    let (buf, truncated) = if total_bytes as usize <= cap {
        let mut buf = Vec::with_capacity(total_bytes as usize);
        fh.read_to_end(&mut buf)?;
        (buf, false)
    } else {
        let start = total_bytes.saturating_sub(cap as u64);
        fh.seek(SeekFrom::Start(start))?;
        let mut buf = vec![0u8; cap];
        let n = fh.read(&mut buf)?;
        buf.truncate(n);
        // Align to the next newline boundary for JSONL files so we never return a half-sliced line.
        if matches!(
            file,
            RemoteSessionFileKind::EventsJsonl | RemoteSessionFileKind::LlmTraceJsonl
        ) && let Some(nl) = buf.iter().position(|&b| b == b'\n')
        {
            buf.drain(..=nl);
        }
        (buf, true)
    };

    let text = String::from_utf8_lossy(&buf);
    Ok((
        RemotePath::from(path.display().to_string()),
        redactor.redact_text(&text),
        truncated,
        total_bytes,
    ))
}

/// Rewinds a remote thread's `events.jsonl` head via `qioqio-harness tree --rollback`.
pub async fn rewind_session(thread_id: &str, event_id: &str) -> DaemonResult<String> {
    let trimmed = event_id.trim();
    if trimmed.is_empty() {
        return Err(DaemonError::InvalidTarget(
            "event_id must not be empty".to_owned(),
        ));
    }
    let session_dir = resolve_remote_desktop_session_dir(thread_id);
    let events_log = session_dir.join("events.jsonl");
    if !events_log.is_file() {
        return Err(DaemonError::InvalidTarget(format!(
            "remote session log '{}' does not exist",
            events_log.display()
        )));
    }
    let harness_bin = find_harness_binary().ok_or_else(|| {
        DaemonError::Backend("qioqio-harness binary not found on remote host".to_owned())
    })?;
    let output = Command::new(&harness_bin)
        .arg("tree")
        .arg("--log")
        .arg(&events_log)
        .arg("--rollback")
        .arg(trimmed)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let msg = if !stderr.trim().is_empty() {
            stderr.trim().to_owned()
        } else {
            stdout.trim().to_owned()
        };
        return Err(DaemonError::Backend(format!("session rewind failed: {msg}")));
    }
    Ok(trimmed.to_owned())
}

/// Executes authoritative L2 context compaction on the remote host via `qioqio-harness compact`.
pub async fn compact_session(
    thread_id: &str,
    workdir: &RemotePath,
    target_tokens: Option<usize>,
    request_id: Option<&str>,
    llm_tunnel_url: Option<&str>,
) -> DaemonResult<String> {
    let session_dir = resolve_remote_desktop_session_dir(thread_id);
    if !session_dir.join("events.jsonl").is_file() {
        return Err(DaemonError::InvalidTarget(format!(
            "remote session '{}' has no events.jsonl to compact",
            session_dir.display()
        )));
    }
    let resolved_wd = expand_remote_path(workdir);
    let harness_bin = find_harness_binary().ok_or_else(|| {
        DaemonError::Backend("qioqio-harness binary not found on remote host".to_owned())
    })?;
    let mut cmd = Command::new(&harness_bin);
    cmd.arg("compact")
        .arg("--session-dir")
        .arg(&session_dir)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if resolved_wd.is_dir() {
        cmd.current_dir(&resolved_wd);
    }
    if let Some(tokens) = target_tokens {
        cmd.arg("--target-tokens").arg(tokens.to_string());
    }
    if let Some(req_id) = request_id.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--request-id").arg(req_id);
    }
    if let Some(tunnel_url) = llm_tunnel_url {
        cmd.env("QIOQIO_GATEWAY_BASE_URL", tunnel_url)
            .env("QIOQIO_GATEWAY_CONTROL_URL", tunnel_url);
    }
    let output = cmd.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !output.status.success() {
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(DaemonError::Backend(format!("remote compact failed: {detail}")));
    }
    if stdout.is_empty() {
        return Err(DaemonError::Backend(
            "remote compact succeeded with empty JSON output".to_owned(),
        ));
    }
    Ok(stdout)
}

/// Reads the remote host's OpenFact Fact Cloud UI snapshot.
pub fn fact_cloud_snapshot(limit: usize) -> DaemonResult<(RemotePath, bool, Option<String>)> {
    let dir = resolve_remote_facts_dir();
    let remote_path = RemotePath::from(dir.display().to_string());
    if !dir.join("facts.db").is_file() {
        return Ok((remote_path, false, None));
    }
    let store = FactStore::open_dir(&dir)
        .map_err(|e| DaemonError::Backend(format!("open remote fact store: {e}")))?;
    let snap = store
        .ui_snapshot(limit.clamp(1, 500))
        .map_err(|e| DaemonError::Backend(format!("query remote fact snapshot: {e}")))?;
    let json = serde_json::to_string(&snap)?;
    Ok((remote_path, true, Some(json)))
}

/// Reads full fact detail from the remote host's OpenFact Fact Cloud.
pub fn fact_cloud_detail(fact_id: &str) -> DaemonResult<Option<String>> {
    let dir = resolve_remote_facts_dir();
    if !dir.join("facts.db").is_file() {
        return Ok(None);
    }
    let store = FactStore::open_dir(&dir)
        .map_err(|e| DaemonError::Backend(format!("open remote fact store: {e}")))?;
    let detail = store
        .get_detail(fact_id, true, true)
        .map_err(|e| DaemonError::Backend(format!("query remote fact detail: {e}")))?;
    Ok(Some(serde_json::to_string(&detail)?))
}

/// Applies a serialized [`ReviseFactRequest`] mutation to the remote OpenFact Fact Cloud.
pub fn fact_cloud_revise(request_json: &str) -> DaemonResult<(bool, String)> {
    let req: ReviseFactRequest = serde_json::from_str(request_json)
        .map_err(|e| DaemonError::InvalidTarget(format!("invalid ReviseFactRequest JSON: {e}")))?;
    let dir = resolve_remote_facts_dir();
    let store = FactStore::open_dir(&dir)
        .map_err(|e| DaemonError::Backend(format!("open remote fact store: {e}")))?;
    store
        .revise_fact(req)
        .map_err(|e| DaemonError::Backend(format!("revise remote fact: {e}")))?;
    Ok((true, "Fact updated on remote host".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_daemon::DefaultSecretRedactor;
    use serde_json::json;

    #[test]
    fn jsonl_blackboard_write_move_delete_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blackboard.jsonl");
        let (ver, removed) = mutate_jsonl_blackboard(
            &path,
            RemoteBlackboardOp::Write {
                key: "recon/targets".to_owned(),
                layer: BlackboardLayer::Working,
                kind: BlackboardEntryKind::Fact,
                value: json!({"hosts": ["a.example", "b.example"]}),
                author: "user".to_owned(),
            },
        )
        .unwrap();
        assert_eq!(ver, Some(1));
        assert!(!removed);

        let (entries, _) = read_jsonl_blackboard(&path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "recon/targets");
        assert_eq!(entries[0].layer, BlackboardLayer::Working);

        let (ver2, _) = mutate_jsonl_blackboard(
            &path,
            RemoteBlackboardOp::MoveLayer {
                key: "recon/targets".to_owned(),
                layer: BlackboardLayer::Core,
                author: "user".to_owned(),
            },
        )
        .unwrap();
        assert_eq!(ver2, Some(2));
        let (entries2, _) = read_jsonl_blackboard(&path).unwrap();
        assert_eq!(entries2[0].layer, BlackboardLayer::Core);
        assert_eq!(entries2[0].version, 2);

        let (_, deleted) = mutate_jsonl_blackboard(
            &path,
            RemoteBlackboardOp::Delete {
                key: "recon/targets".to_owned(),
                author: "user".to_owned(),
            },
        )
        .unwrap();
        assert!(deleted);
        let (entries3, _) = read_jsonl_blackboard(&path).unwrap();
        assert!(entries3.is_empty());
    }

    #[test]
    fn sqlite_blackboard_write_move_delete_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blackboard.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE bb_entries (
                    key TEXT PRIMARY KEY, layer TEXT NOT NULL, layer_rank INTEGER NOT NULL,
                    kind TEXT NOT NULL, value_json TEXT NOT NULL, author TEXT NOT NULL,
                    updated_at TEXT NOT NULL, updated_at_micros INTEGER NOT NULL, version INTEGER NOT NULL
                );
                CREATE TABLE bb_intents (
                    key TEXT PRIMARY KEY, owner TEXT NOT NULL, acquired_at TEXT NOT NULL,
                    lease_secs INTEGER NOT NULL, note TEXT
                );",
            )
            .unwrap();
        }
        let (v1, _) = mutate_sqlite_blackboard(
            &path,
            RemoteBlackboardOp::Write {
                key: "finding/sqli".to_owned(),
                layer: BlackboardLayer::Core,
                kind: BlackboardEntryKind::Finding,
                value: json!("verified"),
                author: "worker".to_owned(),
            },
        )
        .unwrap();
        assert_eq!(v1, Some(1));
        let (entries, _) = read_sqlite_blackboard(&path).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "finding/sqli");
        assert_eq!(entries[0].layer, BlackboardLayer::Core);

        let (_, removed) = mutate_sqlite_blackboard(
            &path,
            RemoteBlackboardOp::Delete {
                key: "finding/sqli".to_owned(),
                author: "user".to_owned(),
            },
        )
        .unwrap();
        assert!(removed);
        let (entries_after, _) = read_sqlite_blackboard(&path).unwrap();
        assert!(entries_after.is_empty());
    }

    #[test]
    fn read_session_file_aligns_jsonl_tail_to_newline() {
        let dir = tempfile::tempdir().unwrap();
        let events_path = dir.path().join("events.jsonl");
        let mut content = String::new();
        for i in 0..300 {
            content.push_str(&format!("{{\"seq\":{i},\"pad\":\"{:0>40}\"}}\n", i));
        }
        fs::write(&events_path, &content).unwrap();

        let redactor = DefaultSecretRedactor::new();
        let (_, tail, truncated, total) = read_session_file_at(
            &events_path,
            RemoteSessionFileKind::EventsJsonl,
            Some(4096),
            &redactor,
        )
        .unwrap();

        assert!(truncated);
        assert_eq!(total as usize, content.len());
        for line in tail.lines() {
            assert!(
                serde_json::from_str::<Value>(line).is_ok(),
                "tail line must be valid JSON: {line}"
            );
        }
    }
}
