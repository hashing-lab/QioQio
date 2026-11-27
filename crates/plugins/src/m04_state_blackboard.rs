use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery,
    BlackboardStore, ChatMessage, CoreError, CoreResult, Durability, EventEnvelope, EventPayload,
    HarnessPlugin, HookDecision, IntentClaim, ModelHookContext, PluginContext, PluginMetadata,
    Tool, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolSpec,
};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::error::PluginResult;

pub const PLUGIN_ID: &str = "m04_state_blackboard";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonlGitConfig {
    pub path: PathBuf,
    pub auto_git_commit: bool,
    pub commit_prefix: String,
}

impl JsonlGitConfig {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            auto_git_commit: false,
            commit_prefix: "qioqio-bb".to_owned(),
        }
    }
}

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

#[derive(Default)]
struct JsonlState {
    entries: BTreeMap<String, BlackboardEntry>,
    intents: BTreeMap<String, IntentClaim>,
    last_byte_len: u64,
    ends_with_newline: bool,
}

impl JsonlState {
    fn apply_record(&mut self, rec: JsonlRecord) {
        match rec {
            JsonlRecord::Write { mut entry, .. } => {
                let next_version = self
                    .entries
                    .get(&entry.key)
                    .map_or(1, |prev| prev.version.saturating_add(1));
                if entry.version == 0 {
                    entry.version = next_version;
                }
                self.entries.insert(entry.key.clone(), entry);
            }
            JsonlRecord::Delete { key, .. } => {
                self.entries.remove(&key);
            }
            JsonlRecord::ClaimIntent { claim, .. } => {
                self.intents.insert(claim.key.clone(), claim);
            }
            JsonlRecord::ReleaseIntent { key, .. } => {
                self.intents.remove(&key);
            }
        }
    }
}

fn lockfile_path_for(jsonl_path: &Path) -> PathBuf {
    let mut os = jsonl_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

struct AdvisoryFileLock(File);

impl AdvisoryFileLock {
    fn acquire_exclusive(lock_path: &Path) -> CoreResult<Self> {
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        file.lock()?;
        Ok(Self(file))
    }

    fn acquire_shared(lock_path: &Path) -> CoreResult<Self> {
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)?;
        file.lock_shared()?;
        Ok(Self(file))
    }
}

impl Drop for AdvisoryFileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn sync_jsonl_state(path: &Path, state: &mut JsonlState) -> CoreResult<()> {
    if !path.exists() {
        return Ok(());
    }
    let meta = std::fs::metadata(path)?;
    let len = meta.len();
    if len <= state.last_byte_len {
        return Ok(());
    }

    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(state.last_byte_len))?;
    let mut delta = Vec::new();
    file.read_to_end(&mut delta)?;

    let mut pos = 0usize;
    let mut consumed = 0usize;
    while pos < delta.len() {
        let Some(offset) = delta[pos..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let line_end = pos + offset;
        let next_pos = line_end + 1;
        let line_str = std::str::from_utf8(&delta[pos..line_end]).map_err(|e| {
            CoreError::Blackboard(format!("non-utf8 delta in blackboard jsonl: {e}"))
        })?;
        let trimmed = line_str.trim();
        if !trimmed.is_empty() {
            let rec: JsonlRecord = serde_json::from_str(trimmed).map_err(|e| {
                CoreError::Blackboard(format!("corrupt delta record in blackboard jsonl: {e}"))
            })?;
            state.apply_record(rec);
        }
        consumed = next_pos;
        pos = next_pos;
    }

    if consumed > 0 {
        state.last_byte_len = state.last_byte_len.saturating_add(consumed as u64);
        state.ends_with_newline = true;
    }
    Ok(())
}

fn append_jsonl_record(path: &Path, state: &mut JsonlState, rec: &JsonlRecord) -> CoreResult<()> {
    let mut line = String::new();
    if !state.ends_with_newline {
        line.push('\n');
    }
    line.push_str(&serde_json::to_string(rec)?);
    line.push('\n');

    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    file.sync_data()?;

    state.ends_with_newline = true;
    state.last_byte_len = std::fs::metadata(path)
        .map(|m| m.len())
        .unwrap_or_else(|_| state.last_byte_len.saturating_add(line.len() as u64));
    Ok(())
}

fn maybe_git_commit(config: &JsonlGitConfig, op_label: &str, key: &str) -> CoreResult<()> {
    if !config.auto_git_commit {
        return Ok(());
    }
    let dir = config
        .path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = config
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("blackboard.jsonl");

    let add_out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("add")
        .arg(file_name)
        .output()
        .map_err(|e| CoreError::Blackboard(format!("git add failed: {e}")))?;
    if !add_out.status.success() {
        return Err(CoreError::Blackboard(format!(
            "git add failed: {}",
            String::from_utf8_lossy(&add_out.stderr).trim()
        )));
    }

    let msg = format!("{}: {} {}", config.commit_prefix, op_label, key);
    let has_user_name = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "user.name"])
        .output()
        .is_ok_and(|o| o.status.success() && !o.stdout.is_empty());

    let mut commit_cmd = Command::new("git");
    commit_cmd.arg("-C").arg(dir);
    if !has_user_name {
        commit_cmd
            .args(["-c", "user.name=qioqio-harness"])
            .args(["-c", "user.email=qioqio@localhost"]);
    }
    commit_cmd
        .args(["commit", "--no-gpg-sign", "-m"])
        .arg(&msg);

    let commit_out = commit_cmd
        .output()
        .map_err(|e| CoreError::Blackboard(format!("git commit failed: {e}")))?;
    if !commit_out.status.success() {
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&commit_out.stdout),
            String::from_utf8_lossy(&commit_out.stderr)
        );
        if !combined.contains("nothing to commit") {
            return Err(CoreError::Blackboard(format!(
                "git commit failed: {}",
                combined.trim()
            )));
        }
    }
    Ok(())
}

pub struct JsonlGitStore {
    config: Arc<JsonlGitConfig>,
    state: Arc<Mutex<JsonlState>>,
    lock_path: Arc<PathBuf>,
}

impl JsonlGitStore {
    pub fn open(config: JsonlGitConfig) -> PluginResult<Self> {
        if let Some(parent) = config.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let lock_path = lockfile_path_for(&config.path);
        let _file_lock = AdvisoryFileLock::acquire_exclusive(&lock_path)
            .map_err(|e| crate::error::PluginError::Blackboard(e.to_string()))?;

        let mut state = JsonlState {
            entries: BTreeMap::new(),
            intents: BTreeMap::new(),
            last_byte_len: 0,
            ends_with_newline: true,
        };

        if config.path.exists() {
            let bytes = std::fs::read(&config.path)?;
            let mut pos = 0usize;
            let mut last_valid_end = 0usize;
            let mut truncate_to: Option<usize> = None;

            while pos < bytes.len() {
                let rel_nl = bytes[pos..].iter().position(|&b| b == b'\n');
                let (line_end, has_nl, next_pos) = match rel_nl {
                    Some(offset) => (pos + offset, true, pos + offset + 1),
                    None => (bytes.len(), false, bytes.len()),
                };
                let is_last_line = next_pos == bytes.len();
                let line_slice = &bytes[pos..line_end];

                let line_str = match std::str::from_utf8(line_slice) {
                    Ok(s) => s,
                    Err(err) => {
                        if is_last_line && !has_nl {
                            tracing::warn!(
                                path = %config.path.display(),
                                error = %err,
                                "recovering truncated non-utf8 trailing line in blackboard jsonl"
                            );
                            truncate_to = Some(last_valid_end);
                            break;
                        }
                        return Err(crate::error::PluginError::Blackboard(format!(
                            "non-utf8 blackboard line in {}: {err}",
                            config.path.display()
                        )));
                    }
                };

                let trimmed = line_str.trim();
                if trimmed.is_empty() {
                    last_valid_end = next_pos;
                    pos = next_pos;
                    continue;
                }

                match serde_json::from_str::<JsonlRecord>(trimmed) {
                    Ok(rec) => {
                        state.apply_record(rec);
                        last_valid_end = next_pos;
                    }
                    Err(err) => {
                        if is_last_line && !has_nl {
                            tracing::warn!(
                                path = %config.path.display(),
                                error = %err,
                                "recovering truncated trailing line in blackboard jsonl"
                            );
                            truncate_to = Some(last_valid_end);
                            break;
                        }
                        return Err(crate::error::PluginError::Blackboard(format!(
                            "corrupt blackboard record in {}: {err}",
                            config.path.display()
                        )));
                    }
                }
                pos = next_pos;
            }

            let effective_len = if let Some(len) = truncate_to {
                let file = OpenOptions::new().write(true).open(&config.path)?;
                file.set_len(u64::try_from(len).unwrap_or(u64::MAX))?;
                file.sync_all()?;
                len.min(bytes.len())
            } else {
                bytes.len()
            };

            let remaining = &bytes[..effective_len];
            state.last_byte_len = u64::try_from(effective_len).unwrap_or(0);
            state.ends_with_newline = remaining.is_empty() || remaining.ends_with(b"\n");
        }

        Ok(Self {
            config: Arc::new(config),
            state: Arc::new(Mutex::new(state)),
            lock_path: Arc::new(lock_path),
        })
    }

    pub fn path(&self) -> &Path {
        &self.config.path
    }

    async fn with_locked_tx<F, T>(&self, exclusive: bool, f: F) -> CoreResult<T>
    where
        F: FnOnce(&JsonlGitConfig, &mut JsonlState) -> CoreResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let mut guard = Arc::clone(&self.state).lock_owned().await;
        let config = Arc::clone(&self.config);
        let lock_path = Arc::clone(&self.lock_path);
        tokio::task::spawn_blocking(move || {
            let _file_lock = if exclusive {
                AdvisoryFileLock::acquire_exclusive(&lock_path)?
            } else {
                AdvisoryFileLock::acquire_shared(&lock_path)?
            };
            sync_jsonl_state(&config.path, &mut guard)?;
            f(&config, &mut guard)
        })
        .await
        .map_err(|e| CoreError::Blackboard(format!("jsonl blocking task failed: {e}")))?
    }
}

#[async_trait]
impl BlackboardStore for JsonlGitStore {
    async fn read(&self, key: &str) -> CoreResult<Option<BlackboardEntry>> {
        let key = key.to_owned();
        self.with_locked_tx(false, move |_, state| Ok(state.entries.get(&key).cloned()))
            .await
    }

    async fn write(&self, mut entry: BlackboardEntry) -> CoreResult<u64> {
        if entry.key.is_empty() {
            return Err(CoreError::Blackboard(
                "blackboard entry key must not be empty".to_owned(),
            ));
        }
        self.with_locked_tx(true, move |config, state| {
            let next_version = state
                .entries
                .get(&entry.key)
                .map_or(1, |prev| prev.version.saturating_add(1));
            entry.version = next_version;
            let rec = JsonlRecord::Write {
                entry: entry.clone(),
                ts: Utc::now(),
            };
            append_jsonl_record(&config.path, state, &rec)?;
            let key = entry.key.clone();
            state.entries.insert(key.clone(), entry);
            maybe_git_commit(config, "write", &key)?;
            Ok(next_version)
        })
        .await
    }

    async fn delete(&self, key: &str, author: &AgentId) -> CoreResult<bool> {
        let key = key.to_owned();
        let author = author.clone();
        self.with_locked_tx(true, move |config, state| {
            if !state.entries.contains_key(&key) {
                return Ok(false);
            }
            let rec = JsonlRecord::Delete {
                key: key.clone(),
                author,
                ts: Utc::now(),
            };
            append_jsonl_record(&config.path, state, &rec)?;
            state.entries.remove(&key);
            maybe_git_commit(config, "delete", &key)?;
            Ok(true)
        })
        .await
    }

    async fn list(&self, query: BlackboardQuery) -> CoreResult<Vec<BlackboardEntry>> {
        self.with_locked_tx(false, move |_, state| {
            let mut matches: Vec<BlackboardEntry> = state
                .entries
                .values()
                .filter(|entry| {
                    if let Some(layer) = query.layer
                        && entry.layer != layer
                    {
                        return false;
                    }
                    if let Some(kind) = query.kind
                        && entry.kind != kind
                    {
                        return false;
                    }
                    if let Some(prefix) = &query.prefix
                        && !entry.key.starts_with(prefix)
                    {
                        return false;
                    }
                    true
                })
                .cloned()
                .collect();

            matches.sort_by(|a, b| {
                a.layer
                    .cmp(&b.layer)
                    .then_with(|| Reverse(a.updated_at).cmp(&Reverse(b.updated_at)))
                    .then_with(|| a.key.cmp(&b.key))
            });
            matches.truncate(query.top_k);
            Ok(matches)
        })
        .await
    }

    async fn claim_intent(&self, claim: IntentClaim) -> CoreResult<bool> {
        if claim.key.is_empty() {
            return Err(CoreError::Blackboard(
                "intent claim key must not be empty".to_owned(),
            ));
        }
        let now = Utc::now();
        self.with_locked_tx(true, move |config, state| {
            if let Some(existing) = state.intents.get(&claim.key)
                && !existing.is_expired_at(now)
                && existing.owner != claim.owner
            {
                return Ok(false);
            }
            let rec = JsonlRecord::ClaimIntent {
                claim: claim.clone(),
                ts: now,
            };
            append_jsonl_record(&config.path, state, &rec)?;
            let key = claim.key.clone();
            state.intents.insert(key.clone(), claim);
            maybe_git_commit(config, "claim_intent", &key)?;
            Ok(true)
        })
        .await
    }

    async fn release_intent(&self, key: &str, owner: &AgentId) -> CoreResult<bool> {
        let now = Utc::now();
        let key = key.to_owned();
        let owner = owner.clone();
        self.with_locked_tx(true, move |config, state| {
            let outcome = match state.intents.get(&key) {
                Some(existing) if existing.is_expired_at(now) => {
                    Some((false, "release_expired_intent"))
                }
                Some(existing) if existing.owner == owner => Some((true, "release_intent")),
                _ => None,
            };
            let Some((released, commit_label)) = outcome else {
                return Ok(false);
            };
            let rec = JsonlRecord::ReleaseIntent {
                key: key.clone(),
                owner,
                ts: now,
            };
            append_jsonl_record(&config.path, state, &rec)?;
            state.intents.remove(&key);
            maybe_git_commit(config, commit_label, &key)?;
            Ok(released)
        })
        .await
    }

    async fn list_intents(&self) -> CoreResult<Vec<IntentClaim>> {
        let now = Utc::now();
        self.with_locked_tx(true, move |_, state| {
            state.intents.retain(|_, claim| !claim.is_expired_at(now));
            Ok(state.intents.values().cloned().collect())
        })
        .await
    }
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

pub struct SqliteWalStore {
    conn: Arc<StdMutex<Connection>>,
}

impl SqliteWalStore {
    pub fn open(path: impl AsRef<Path>) -> PluginResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_millis(5000))?;

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut attempt: u64 = 0;
        loop {
            let setup_res = (|| -> PluginResult<()> {
                let mode: String =
                    conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
                if !mode.eq_ignore_ascii_case("wal") {
                    conn.execute_batch("PRAGMA journal_mode = WAL;")?;
                }
                conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
                Self::init_schema(&mut conn)?;
                Ok(())
            })();

            match setup_res {
                Ok(()) => {
                    return Ok(Self {
                        conn: Arc::new(StdMutex::new(conn)),
                    });
                }
                Err(crate::error::PluginError::Sqlite(err))
                    if is_sqlite_busy(&err) && Instant::now() < deadline =>
                {
                    let jitter = (attempt
                        .wrapping_mul(7)
                        .wrapping_add(u64::from(std::process::id()) % 13))
                        % 25;
                    let backoff_ms = 5 + jitter;
                    attempt = attempt.saturating_add(1);
                    std::thread::sleep(Duration::from_millis(backoff_ms));
                }
                Err(err) => return Err(err),
            }
        }
    }

    pub fn open_in_memory() -> PluginResult<Self> {
        let mut conn = Connection::open_in_memory()?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        Self::init_schema(&mut conn)?;
        Ok(Self {
            conn: Arc::new(StdMutex::new(conn)),
        })
    }

    pub fn journal_mode(&self) -> PluginResult<String> {
        let guard = self.conn.lock().map_err(|_| {
            crate::error::PluginError::Blackboard("sqlite connection mutex poisoned".to_owned())
        })?;
        let mode: String = guard.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        Ok(mode)
    }

    fn init_schema(conn: &mut Connection) -> PluginResult<()> {
        let existing: i64 = conn.query_row(
            "SELECT count(*) FROM sqlite_master
             WHERE name IN ('bb_entries', 'bb_intents', 'idx_bb_entries_order')",
            [],
            |row| row.get(0),
        )?;
        if existing == 3 {
            return Ok(());
        }

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS bb_entries (
                key TEXT PRIMARY KEY,
                layer TEXT NOT NULL,
                layer_rank INTEGER NOT NULL,
                kind TEXT NOT NULL,
                value_json TEXT NOT NULL,
                author TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                updated_at_micros INTEGER NOT NULL,
                version INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_bb_entries_order
                ON bb_entries(layer_rank ASC, updated_at_micros DESC, key ASC);
            CREATE TABLE IF NOT EXISTS bb_intents (
                key TEXT PRIMARY KEY,
                owner TEXT NOT NULL,
                acquired_at TEXT NOT NULL,
                lease_secs INTEGER NOT NULL,
                note TEXT
            );",
        )?;
        tx.commit()?;
        Ok(())
    }

    async fn run_blocking<F, T>(&self, f: F) -> CoreResult<T>
    where
        F: FnOnce(&mut Connection) -> CoreResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| CoreError::Blackboard("sqlite connection mutex poisoned".to_owned()))?;
            f(&mut guard)
        })
        .await
        .map_err(|e| CoreError::Blackboard(format!("sqlite blocking task failed: {e}")))?
    }
}

fn layer_to_str(layer: BlackboardLayer) -> (&'static str, i64) {
    match layer {
        BlackboardLayer::Core => ("core", 0),
        BlackboardLayer::Working => ("working", 1),
        BlackboardLayer::Archive => ("archive", 2),
    }
}

fn str_to_layer(s: &str) -> CoreResult<BlackboardLayer> {
    match s {
        "core" => Ok(BlackboardLayer::Core),
        "working" => Ok(BlackboardLayer::Working),
        "archive" => Ok(BlackboardLayer::Archive),
        other => Err(CoreError::Blackboard(format!(
            "unknown blackboard layer '{other}'"
        ))),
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

fn str_to_kind(s: &str) -> CoreResult<BlackboardEntryKind> {
    match s {
        "fact" => Ok(BlackboardEntryKind::Fact),
        "intent" => Ok(BlackboardEntryKind::Intent),
        "hint" => Ok(BlackboardEntryKind::Hint),
        "finding" => Ok(BlackboardEntryKind::Finding),
        other => Err(CoreError::Blackboard(format!(
            "unknown blackboard entry kind '{other}'"
        ))),
    }
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<BlackboardEntry> {
    let key: String = row.get(0)?;
    let layer_s: String = row.get(1)?;
    let kind_s: String = row.get(2)?;
    let value_json: String = row.get(3)?;
    let author_s: String = row.get(4)?;
    let updated_s: String = row.get(5)?;
    let version_i: i64 = row.get(6)?;

    let layer = str_to_layer(&layer_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let kind = str_to_kind(&kind_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let value: Value = serde_json::from_str(&value_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let updated_at = DateTime::parse_from_rfc3339(&updated_s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
        })?;
    let version = u64::try_from(version_i).unwrap_or(0);

    Ok(BlackboardEntry {
        key,
        layer,
        kind,
        value,
        author: AgentId::from_string(author_s),
        updated_at,
        version,
    })
}

fn row_to_intent(row: &rusqlite::Row<'_>) -> rusqlite::Result<IntentClaim> {
    let key: String = row.get(0)?;
    let owner_s: String = row.get(1)?;
    let acquired_s: String = row.get(2)?;
    let lease_i: i64 = row.get(3)?;
    let note: Option<String> = row.get(4)?;

    let acquired_at = DateTime::parse_from_rfc3339(&acquired_s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
        })?;
    let lease_secs = u64::try_from(lease_i).unwrap_or(0);

    Ok(IntentClaim {
        key,
        owner: AgentId::from_string(owner_s),
        acquired_at,
        lease_secs,
        note,
    })
}

fn escape_like_prefix(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len());
    for ch in prefix.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

fn map_sql_err(err: rusqlite::Error) -> CoreError {
    CoreError::Blackboard(err.to_string())
}

#[async_trait]
impl BlackboardStore for SqliteWalStore {
    async fn read(&self, key: &str) -> CoreResult<Option<BlackboardEntry>> {
        let key = key.to_owned();
        self.run_blocking(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT key, layer, kind, value_json, author, updated_at, version
                     FROM bb_entries WHERE key = ?1",
                )
                .map_err(map_sql_err)?;
            stmt.query_row(params![key], row_to_entry)
                .optional()
                .map_err(map_sql_err)
        })
        .await
    }

    async fn write(&self, entry: BlackboardEntry) -> CoreResult<u64> {
        if entry.key.is_empty() {
            return Err(CoreError::Blackboard(
                "blackboard entry key must not be empty".to_owned(),
            ));
        }
        self.run_blocking(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;
            let prev: Option<i64> = tx
                .query_row(
                    "SELECT version FROM bb_entries WHERE key = ?1",
                    params![&entry.key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;
            let next_ver = prev.map_or(1u64, |v| u64::try_from(v).unwrap_or(0).saturating_add(1));
            let next_ver_i = i64::try_from(next_ver).unwrap_or(i64::MAX);
            let (layer_str, layer_rank) = layer_to_str(entry.layer);
            let kind_str = kind_to_str(entry.kind);
            let value_json = serde_json::to_string(&entry.value)?;
            let updated_str = entry.updated_at.to_rfc3339();
            let updated_micros = entry.updated_at.timestamp_micros();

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
                    entry.key,
                    layer_str,
                    layer_rank,
                    kind_str,
                    value_json,
                    entry.author.as_str(),
                    updated_str,
                    updated_micros,
                    next_ver_i
                ],
            )
            .map_err(map_sql_err)?;
            tx.commit().map_err(map_sql_err)?;
            Ok(next_ver)
        })
        .await
    }

    async fn delete(&self, key: &str, _author: &AgentId) -> CoreResult<bool> {
        let key = key.to_owned();
        self.run_blocking(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;
            let changed = tx
                .execute("DELETE FROM bb_entries WHERE key = ?1", params![key])
                .map_err(map_sql_err)?;
            tx.commit().map_err(map_sql_err)?;
            Ok(changed > 0)
        })
        .await
    }

    async fn list(&self, query: BlackboardQuery) -> CoreResult<Vec<BlackboardEntry>> {
        self.run_blocking(move |conn| {
            let mut sql = String::from(
                "SELECT key, layer, kind, value_json, author, updated_at, version FROM bb_entries",
            );
            let mut clauses: Vec<&'static str> = Vec::new();
            let mut values: Vec<rusqlite::types::Value> = Vec::new();

            if let Some(layer) = query.layer {
                clauses.push("layer = ?");
                values.push(rusqlite::types::Value::Text(
                    layer_to_str(layer).0.to_owned(),
                ));
            }
            if let Some(kind) = query.kind {
                clauses.push("kind = ?");
                values.push(rusqlite::types::Value::Text(kind_to_str(kind).to_owned()));
            }
            if let Some(prefix) = &query.prefix {
                clauses.push("key LIKE ? ESCAPE '\\'");
                values.push(rusqlite::types::Value::Text(format!(
                    "{}%",
                    escape_like_prefix(prefix)
                )));
            }

            if !clauses.is_empty() {
                sql.push_str(" WHERE ");
                sql.push_str(&clauses.join(" AND "));
            }
            sql.push_str(" ORDER BY layer_rank ASC, updated_at_micros DESC, key ASC LIMIT ?");
            let limit_i = i64::try_from(query.top_k).unwrap_or(i64::MAX);
            values.push(rusqlite::types::Value::Integer(limit_i));

            let mut stmt = conn.prepare(&sql).map_err(map_sql_err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), row_to_entry)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)?);
            }
            Ok(out)
        })
        .await
    }

    async fn claim_intent(&self, claim: IntentClaim) -> CoreResult<bool> {
        if claim.key.is_empty() {
            return Err(CoreError::Blackboard(
                "intent claim key must not be empty".to_owned(),
            ));
        }
        self.run_blocking(move |conn| {
            let now = Utc::now();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;

            let existing_opt: Option<IntentClaim> = tx
                .query_row(
                    "SELECT key, owner, acquired_at, lease_secs, note FROM bb_intents WHERE key = ?1",
                    params![&claim.key],
                    row_to_intent,
                )
                .optional()
                .map_err(map_sql_err)?;

            if let Some(existing) = existing_opt
                && !existing.is_expired_at(now)
                && existing.owner != claim.owner
            {
                tx.rollback().map_err(map_sql_err)?;
                return Ok(false);
            }

            let acquired_str = claim.acquired_at.to_rfc3339();
            let lease_i = i64::try_from(claim.lease_secs).unwrap_or(i64::MAX);
            tx.execute(
                "INSERT INTO bb_intents (key, owner, acquired_at, lease_secs, note)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(key) DO UPDATE SET
                    owner = excluded.owner,
                    acquired_at = excluded.acquired_at,
                    lease_secs = excluded.lease_secs,
                    note = excluded.note",
                params![
                    claim.key,
                    claim.owner.as_str(),
                    acquired_str,
                    lease_i,
                    claim.note
                ],
            )
            .map_err(map_sql_err)?;
            tx.commit().map_err(map_sql_err)?;
            Ok(true)
        })
        .await
    }

    async fn release_intent(&self, key: &str, owner: &AgentId) -> CoreResult<bool> {
        let key = key.to_owned();
        let owner = owner.clone();
        self.run_blocking(move |conn| {
            let now = Utc::now();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;

            let existing_opt: Option<IntentClaim> = tx
                .query_row(
                    "SELECT key, owner, acquired_at, lease_secs, note FROM bb_intents WHERE key = ?1",
                    params![&key],
                    row_to_intent,
                )
                .optional()
                .map_err(map_sql_err)?;

            match existing_opt {
                Some(existing) if existing.is_expired_at(now) => {
                    tx.execute("DELETE FROM bb_intents WHERE key = ?1", params![&key])
                        .map_err(map_sql_err)?;
                    tx.commit().map_err(map_sql_err)?;
                    Ok(false)
                }
                Some(existing) if existing.owner == owner => {
                    tx.execute("DELETE FROM bb_intents WHERE key = ?1", params![&key])
                        .map_err(map_sql_err)?;
                    tx.commit().map_err(map_sql_err)?;
                    Ok(true)
                }
                _ => {
                    tx.rollback().map_err(map_sql_err)?;
                    Ok(false)
                }
            }
        })
        .await
    }

    async fn list_intents(&self) -> CoreResult<Vec<IntentClaim>> {
        self.run_blocking(move |conn| {
            let now = Utc::now();
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sql_err)?;

            let all: Vec<IntentClaim> = {
                let mut stmt = tx
                    .prepare("SELECT key, owner, acquired_at, lease_secs, note FROM bb_intents ORDER BY key ASC")
                    .map_err(map_sql_err)?;
                let rows = stmt.query_map([], row_to_intent).map_err(map_sql_err)?;
                let mut items = Vec::new();
                for r in rows {
                    items.push(r.map_err(map_sql_err)?);
                }
                items
            };

            let mut active = Vec::new();
            for claim in all {
                if claim.is_expired_at(now) {
                    tx.execute("DELETE FROM bb_intents WHERE key = ?1", params![&claim.key])
                        .map_err(map_sql_err)?;
                } else {
                    active.push(claim);
                }
            }
            tx.commit().map_err(map_sql_err)?;
            Ok(active)
        })
        .await
    }
}

fn default_auto_project_layers() -> Vec<BlackboardLayer> {
    vec![BlackboardLayer::Core, BlackboardLayer::Working]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackboardPluginConfig {
    pub core_top_k: usize,
    pub working_top_k: usize,
    pub archive_top_k: usize,
    pub intents_top_k: usize,
    pub max_projection_chars: usize,
    pub default_lease_secs: u64,
    #[serde(default = "default_auto_project_layers")]
    pub auto_project_layers: Vec<BlackboardLayer>,
}

impl Default for BlackboardPluginConfig {
    fn default() -> Self {
        Self {
            core_top_k: 8,
            working_top_k: 12,
            archive_top_k: 8,
            intents_top_k: 16,
            max_projection_chars: 6_000,
            default_lease_secs: 120,
            auto_project_layers: default_auto_project_layers(),
        }
    }
}

pub struct StateBlackboardPlugin {
    meta: PluginMetadata,
    config: BlackboardPluginConfig,
    fallback_store: Arc<dyn BlackboardStore>,
}

impl StateBlackboardPlugin {
    pub fn new(config: BlackboardPluginConfig, fallback_store: Arc<dyn BlackboardStore>) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "state_blackboard".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Tiered Core/Working/Archive blackboard projection, JsonlGitStore & SqliteWalStore backends, and atomic intent locks.".to_owned(),
            },
            config,
            fallback_store,
        }
    }

    pub fn config(&self) -> &BlackboardPluginConfig {
        &self.config
    }
}

impl Default for StateBlackboardPlugin {
    fn default() -> Self {
        Self::new(
            BlackboardPluginConfig::default(),
            Arc::new(qioqio_core::InMemoryBlackboardStore::new()),
        )
    }
}

fn truncate_chars_safe(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}\n... [projection truncated]")
    } else {
        prefix
    }
}

fn format_entry_line(entry: &BlackboardEntry) -> String {
    let val_str = serde_json::to_string(&entry.value).unwrap_or_else(|_| "null".to_owned());
    let summary = truncate_chars_safe(&val_str, 240);
    format!(
        "- {} ({}, v{}, by {}): {}",
        entry.key,
        kind_to_str(entry.kind),
        entry.version,
        entry.author.as_str(),
        summary
    )
}

#[async_trait]
impl HarnessPlugin for StateBlackboardPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let s = Arc::clone(&self.fallback_store);
        vec![
            Arc::new(BbReadTool {
                store: Arc::clone(&s),
            }),
            Arc::new(BbWriteTool {
                store: Arc::clone(&s),
            }),
            Arc::new(BbDeleteTool {
                store: Arc::clone(&s),
            }),
            Arc::new(BbListTool {
                store: Arc::clone(&s),
            }),
            Arc::new(BbClaimTool {
                store: Arc::clone(&s),
                default_lease_secs: self.config.default_lease_secs,
            }),
            Arc::new(BbReleaseTool { store: s }),
        ]
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if self.config.auto_project_layers.is_empty() {
            return Ok(HookDecision::Continue);
        }

        let project_core = self
            .config
            .auto_project_layers
            .contains(&BlackboardLayer::Core);
        let project_working = self
            .config
            .auto_project_layers
            .contains(&BlackboardLayer::Working);
        let project_archive = self
            .config
            .auto_project_layers
            .contains(&BlackboardLayer::Archive);

        let core = if project_core && self.config.core_top_k > 0 {
            ctx.blackboard
                .list(BlackboardQuery {
                    layer: Some(BlackboardLayer::Core),
                    kind: None,
                    prefix: None,
                    top_k: self.config.core_top_k,
                })
                .await?
        } else {
            Vec::new()
        };

        let working = if project_working && self.config.working_top_k > 0 {
            ctx.blackboard
                .list(BlackboardQuery {
                    layer: Some(BlackboardLayer::Working),
                    kind: None,
                    prefix: None,
                    top_k: self.config.working_top_k,
                })
                .await?
        } else {
            Vec::new()
        };

        let archive = if project_archive && self.config.archive_top_k > 0 {
            ctx.blackboard
                .list(BlackboardQuery {
                    layer: Some(BlackboardLayer::Archive),
                    kind: None,
                    prefix: None,
                    top_k: self.config.archive_top_k,
                })
                .await?
        } else {
            Vec::new()
        };

        let intents = if self.config.intents_top_k > 0 {
            let mut items = ctx.blackboard.list_intents().await?;
            items.truncate(self.config.intents_top_k);
            items
        } else {
            Vec::new()
        };

        if core.is_empty() && working.is_empty() && archive.is_empty() && intents.is_empty() {
            return Ok(HookDecision::Continue);
        }

        let mut blocks = vec!["[Shared Blackboard Projection]".to_owned()];
        if !core.is_empty() {
            let mut lines = vec!["[Core]".to_owned()];
            lines.extend(core.iter().map(format_entry_line));
            blocks.push(lines.join("\n"));
        }
        if !working.is_empty() {
            let mut lines = vec!["[Working]".to_owned()];
            lines.extend(working.iter().map(format_entry_line));
            blocks.push(lines.join("\n"));
        }
        if !archive.is_empty() {
            let mut lines = vec!["[Archive]".to_owned()];
            lines.extend(archive.iter().map(format_entry_line));
            blocks.push(lines.join("\n"));
        }
        if !intents.is_empty() {
            let mut lines = vec!["[Active Intent Locks]".to_owned()];
            for claim in &intents {
                let note = claim.note.as_deref().unwrap_or("");
                lines.push(format!(
                    "- {} locked by {} (lease={}s) {}",
                    claim.key,
                    claim.owner.as_str(),
                    claim.lease_secs,
                    note
                ));
            }
            blocks.push(lines.join("\n"));
        }

        let rendered = truncate_chars_safe(&blocks.join("\n\n"), self.config.max_projection_chars);
        model_ctx.messages.insert(0, ChatMessage::system(rendered));
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        match call.name.as_str() {
            "bb_read" => exec_bb_read(ctx.blackboard.as_ref(), &call.arguments).await,
            "bb_list" => exec_bb_list(ctx.blackboard.as_ref(), &call.arguments).await,
            "bb_write" => {
                let (out, mutation) =
                    exec_bb_write(ctx.blackboard.as_ref(), &call.arguments, &ctx.agent_id).await?;
                if let Some((key, layer)) = mutation {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            ctx.executor_kind.clone(),
                            EventPayload::BlackboardMutation {
                                op: BlackboardOp::Write,
                                key,
                                layer,
                                author: ctx.agent_id.clone(),
                            },
                        ))
                        .await?;
                }
                Ok(out)
            }
            "bb_delete" => {
                let (out, deleted_key) =
                    exec_bb_delete(ctx.blackboard.as_ref(), &call.arguments, &ctx.agent_id).await?;
                if let Some(key) = deleted_key {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            ctx.executor_kind.clone(),
                            EventPayload::BlackboardMutation {
                                op: BlackboardOp::Delete,
                                key,
                                layer: BlackboardLayer::Working,
                                author: ctx.agent_id.clone(),
                            },
                        ))
                        .await?;
                }
                Ok(out)
            }
            "bb_claim" => {
                let (out, claimed_key) = exec_bb_claim(
                    ctx.blackboard.as_ref(),
                    &call.arguments,
                    &ctx.agent_id,
                    self.config.default_lease_secs,
                )
                .await?;
                if let Some(key) = claimed_key {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            ctx.executor_kind.clone(),
                            EventPayload::BlackboardMutation {
                                op: BlackboardOp::ClaimIntent,
                                key,
                                layer: BlackboardLayer::Working,
                                author: ctx.agent_id.clone(),
                            },
                        ))
                        .await?;
                }
                Ok(out)
            }
            "bb_release" => {
                let (out, released_key) =
                    exec_bb_release(ctx.blackboard.as_ref(), &call.arguments, &ctx.agent_id)
                        .await?;
                if let Some(key) = released_key {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            ctx.executor_kind.clone(),
                            EventPayload::BlackboardMutation {
                                op: BlackboardOp::ReleaseIntent,
                                key,
                                layer: BlackboardLayer::Working,
                                author: ctx.agent_id.clone(),
                            },
                        ))
                        .await?;
                }
                Ok(out)
            }
            _ => next.call(call).await,
        }
    }
}

fn parse_layer_opt(val: Option<&str>) -> CoreResult<Option<BlackboardLayer>> {
    match val {
        None => Ok(None),
        Some(s) => str_to_layer(s).map(Some),
    }
}

fn parse_kind_opt(val: Option<&str>) -> CoreResult<Option<BlackboardEntryKind>> {
    match val {
        None => Ok(None),
        Some(s) => str_to_kind(s).map(Some),
    }
}

async fn exec_bb_read(store: &dyn BlackboardStore, args: &Value) -> CoreResult<ToolOutput> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_read", "missing required string 'key'"))?;
    match store.read(key).await? {
        Some(entry) => Ok(ToolOutput::ok(serde_json::to_string_pretty(&entry)?)
            .with_metadata("found", json!(true))
            .with_metadata("version", json!(entry.version))),
        None => Ok(ToolOutput::ok(json!({"found": false, "key": key}).to_string())
            .with_metadata("found", json!(false))),
    }
}

async fn exec_bb_write(
    store: &dyn BlackboardStore,
    args: &Value,
    author: &AgentId,
) -> CoreResult<(ToolOutput, Option<(String, BlackboardLayer)>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_write", "missing required string 'key'"))?;
    let layer = args
        .get("layer")
        .and_then(Value::as_str)
        .map(str_to_layer)
        .transpose()?
        .unwrap_or(BlackboardLayer::Working);
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .map(str_to_kind)
        .transpose()?
        .unwrap_or(BlackboardEntryKind::Finding);
    let value = args.get("value").cloned().unwrap_or(Value::Null);

    let entry = BlackboardEntry::new(key, layer, kind, value, author.clone());
    let version = store.write(entry).await?;
    let out = ToolOutput::ok(
        json!({"key": key, "layer": layer, "kind": kind, "version": version}).to_string(),
    )
    .with_metadata("version", json!(version));
    Ok((out, Some((key.to_owned(), layer))))
}

async fn exec_bb_delete(
    store: &dyn BlackboardStore,
    args: &Value,
    author: &AgentId,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_delete", "missing required string 'key'"))?;
    let deleted = store.delete(key, author).await?;
    let out = ToolOutput::ok(json!({"key": key, "deleted": deleted}).to_string())
        .with_metadata("deleted", json!(deleted));
    Ok((out, deleted.then(|| key.to_owned())))
}

async fn exec_bb_list(store: &dyn BlackboardStore, args: &Value) -> CoreResult<ToolOutput> {
    let layer = parse_layer_opt(args.get("layer").and_then(Value::as_str))?;
    let kind = parse_kind_opt(args.get("kind").and_then(Value::as_str))?;
    let prefix = args
        .get("prefix")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let top_k = args
        .get("top_k")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(32)
        .clamp(1, 256);

    let entries = store
        .list(BlackboardQuery {
            layer,
            kind,
            prefix,
            top_k,
        })
        .await?;
    let intents = if args
        .get("include_intents")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        store.list_intents().await?
    } else {
        Vec::new()
    };

    let payload = json!({
        "count": entries.len(),
        "entries": entries,
        "intents": intents,
    });
    Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?))
}

async fn exec_bb_claim(
    store: &dyn BlackboardStore,
    args: &Value,
    agent_id: &AgentId,
    default_lease_secs: u64,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_claim", "missing required string 'key'"))?;
    let lease_secs = args
        .get("lease_secs")
        .and_then(Value::as_u64)
        .unwrap_or(default_lease_secs);
    let note = args.get("note").and_then(Value::as_str).map(str::to_owned);

    let claimed = store
        .claim_intent(IntentClaim::new(key, agent_id.clone(), lease_secs, note))
        .await?;
    let out = ToolOutput::ok(
        json!({"key": key, "owner": agent_id.as_str(), "claimed": claimed, "lease_secs": lease_secs})
            .to_string(),
    )
    .with_metadata("claimed", json!(claimed));
    Ok((out, claimed.then(|| key.to_owned())))
}

async fn exec_bb_release(
    store: &dyn BlackboardStore,
    args: &Value,
    agent_id: &AgentId,
) -> CoreResult<(ToolOutput, Option<String>)> {
    let key = args
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::tool("bb_release", "missing required string 'key'"))?;
    let released = store.release_intent(key, agent_id).await?;
    let out = ToolOutput::ok(
        json!({"key": key, "owner": agent_id.as_str(), "released": released}).to_string(),
    )
    .with_metadata("released", json!(released));
    Ok((out, released.then(|| key.to_owned())))
}

struct BbReadTool {
    store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbReadTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({"key": {"type": "string"}}),
        );
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new("bb_read", "Read a single entry from the shared blackboard.", s)
            .with_read_only(true)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        exec_bb_read(self.store.as_ref(), &args).await
    }
}

struct BbWriteTool {
    store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbWriteTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "key": {"type": "string"},
                "layer": {"type": "string", "enum": ["core", "working", "archive"]},
                "kind": {"type": "string", "enum": ["fact", "intent", "hint", "finding"]},
                "value": {}
            }),
        );
        s.insert("required".to_owned(), json!(["key", "value"]));
        ToolSpec::new("bb_write", "Write or update a blackboard entry.", s)
            .with_read_only(false)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_write(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}

struct BbDeleteTool {
    store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbDeleteTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({"key": {"type": "string"}}),
        );
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new("bb_delete", "Delete an entry from the shared blackboard.", s)
            .with_read_only(false)
            .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_delete(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}

struct BbListTool {
    store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbListTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "layer": {"type": "string", "enum": ["core", "working", "archive"]},
                "kind": {"type": "string", "enum": ["fact", "intent", "hint", "finding"]},
                "prefix": {"type": "string"},
                "top_k": {"type": "integer", "minimum": 1, "maximum": 256},
                "include_intents": {"type": "boolean"}
            }),
        );
        ToolSpec::new(
            "bb_list",
            "List bounded top-k entries from the shared blackboard.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["blackboard".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        exec_bb_list(self.store.as_ref(), &args).await
    }
}

struct BbClaimTool {
    store: Arc<dyn BlackboardStore>,
    default_lease_secs: u64,
}

#[async_trait]
impl Tool for BbClaimTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "key": {"type": "string"},
                "lease_secs": {"type": "integer", "minimum": 0},
                "note": {"type": "string"}
            }),
        );
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new(
            "bb_claim",
            "Atomically claim an intent lock on a shared blackboard key.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "lock".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(
            exec_bb_claim(self.store.as_ref(), &args, &ctx.agent_id, self.default_lease_secs)
                .await?
                .0,
        )
    }
}

struct BbReleaseTool {
    store: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for BbReleaseTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({"key": {"type": "string"}}),
        );
        s.insert("required".to_owned(), json!(["key"]));
        ToolSpec::new(
            "bb_release",
            "Release an owned intent lock on the shared blackboard.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["blackboard".to_owned(), "lock".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(exec_bb_release(self.store.as_ref(), &args, &ctx.agent_id).await?.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;
    use qioqio_core::{
        AgentTask, BudgetLimits, DefaultSessionState, EventLog, ExecutionContext, FinishReason,
        HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest,
        LlmResponse, PluginManager, Role, SessionId, SessionState, TokenUsage, ToolCallId,
        ToolRegistry,
    };
    use std::sync::RwLock as StdRwLock;
    use tempfile::TempDir;
    use tokio::task::JoinSet;

    async fn run_store_parity_suite(store: &dyn BlackboardStore) {
        let a1 = AgentId::from_string("agent-1");
        let a2 = AgentId::from_string("agent-2");

        // Empty key errors
        assert!(matches!(
            store
                .write(BlackboardEntry::new(
                    "",
                    BlackboardLayer::Core,
                    BlackboardEntryKind::Fact,
                    json!(1),
                    a1.clone()
                ))
                .await,
            Err(CoreError::Blackboard(_))
        ));
        assert!(matches!(
            store
                .claim_intent(IntentClaim::new("", a1.clone(), 60, None))
                .await,
            Err(CoreError::Blackboard(_))
        ));

        // Monotonic versioning & Fact/Intent/Hint/Finding roundtrip
        let v1 = store
            .write(BlackboardEntry::new(
                "work/1",
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                json!({"msg": "initial"}),
                a1.clone(),
            ))
            .await
            .unwrap();
        assert_eq!(v1, 1);

        let v2 = store
            .write(BlackboardEntry::new(
                "work/1",
                BlackboardLayer::Working,
                BlackboardEntryKind::Finding,
                json!({"msg": "updated"}),
                a1.clone(),
            ))
            .await
            .unwrap();
        assert_eq!(v2, 2);
        assert_eq!(
            store.read("work/1").await.unwrap().unwrap().value,
            json!({"msg": "updated"})
        );

        let mut core_old = BlackboardEntry::new(
            "core/1",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!("goal"),
            a1.clone(),
        );
        core_old.updated_at = Utc::now() - TimeDelta::seconds(30);
        store.write(core_old).await.unwrap();

        store
            .write(BlackboardEntry::new(
                "arch/1",
                BlackboardLayer::Archive,
                BlackboardEntryKind::Hint,
                json!("hint"),
                a1.clone(),
            ))
            .await
            .unwrap();
        store
            .write(BlackboardEntry::new(
                "work/2",
                BlackboardLayer::Working,
                BlackboardEntryKind::Intent,
                json!("intent-note"),
                a1.clone(),
            ))
            .await
            .unwrap();

        let top2 = store
            .list(BlackboardQuery {
                top_k: 2,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(top2.len(), 2);
        assert_eq!(top2[0].key, "core/1");
        assert!(top2[1].key.starts_with("work/"));

        let prefixed = store
            .list(BlackboardQuery {
                prefix: Some("work/".to_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(prefixed.len(), 2);

        assert!(store.delete("arch/1", &a1).await.unwrap());
        assert!(!store.delete("arch/1", &a1).await.unwrap());

        // Intent claims: conflict, renewal, cross-owner release denial, expiry
        assert!(
            store
                .claim_intent(IntentClaim::new("file:a.rs", a1.clone(), 60, None))
                .await
                .unwrap()
        );
        assert!(
            !store
                .claim_intent(IntentClaim::new("file:a.rs", a2.clone(), 60, None))
                .await
                .unwrap()
        );
        assert!(
            store
                .claim_intent(IntentClaim::new(
                    "file:a.rs",
                    a1.clone(),
                    120,
                    Some("renew".to_owned())
                ))
                .await
                .unwrap()
        );
        assert!(!store.release_intent("file:a.rs", &a2).await.unwrap());
        assert!(store.release_intent("file:a.rs", &a1).await.unwrap());
        assert!(
            store
                .claim_intent(IntentClaim::new("file:a.rs", a2.clone(), 60, None))
                .await
                .unwrap()
        );

        let zero_lease = IntentClaim::new("task:zero", a1.clone(), 0, None);
        assert!(store.claim_intent(zero_lease).await.unwrap());
        assert!(
            store
                .claim_intent(IntentClaim::new("task:zero", a2.clone(), 60, None))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn m04_jsonl_git_vs_sqlite_wal_parity() {
        let mem = InMemoryBlackboardStore::new();
        run_store_parity_suite(&mem).await;

        let dir = TempDir::new().unwrap();
        let jsonl_path = dir.path().join("bb/state.jsonl");
        let jsonl_store = JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap();
        run_store_parity_suite(&jsonl_store).await;
        // Reopen persistence
        let jsonl_reopened = JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap();
        assert_eq!(
            jsonl_reopened.read("work/1").await.unwrap().unwrap().version,
            2
        );

        // Git auto-commit test
        let git_dir = TempDir::new().unwrap();
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(git_dir.path())
                .arg("init")
                .output()
                .unwrap()
                .status
                .success()
        );
        let mut git_cfg = JsonlGitConfig::new(git_dir.path().join("blackboard.jsonl"));
        git_cfg.auto_git_commit = true;
        let git_store = JsonlGitStore::open(git_cfg).unwrap();
        git_store
            .write(BlackboardEntry::new(
                "core/goal",
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!("ship it"),
                AgentId::from_string("planner"),
            ))
            .await
            .unwrap();
        let log_out = Command::new("git")
            .arg("-C")
            .arg(git_dir.path())
            .args(["log", "--oneline"])
            .output()
            .unwrap();
        assert!(log_out.status.success());
        assert!(String::from_utf8_lossy(&log_out.stdout).contains("qioqio-bb: write core/goal"));

        // SqliteWalStore in-memory & file WAL
        let sql_mem = SqliteWalStore::open_in_memory().unwrap();
        run_store_parity_suite(&sql_mem).await;

        let db_path = dir.path().join("bb.sqlite");
        let sql_file = SqliteWalStore::open(&db_path).unwrap();
        assert_eq!(sql_file.journal_mode().unwrap().to_lowercase(), "wal");
        run_store_parity_suite(&sql_file).await;
        let sql_reopened = SqliteWalStore::open(&db_path).unwrap();
        assert_eq!(
            sql_reopened.read("work/1").await.unwrap().unwrap().version,
            2
        );
    }

    #[tokio::test]
    async fn m04_jsonl_crash_recovery_and_64_way_contention() {
        let dir = TempDir::new().unwrap();
        let jsonl_path = dir.path().join("crash.jsonl");
        let store = Arc::new(JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap());
        store
            .write(BlackboardEntry::new(
                "k1",
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!("ok"),
                AgentId::from_string("a1"),
            ))
            .await
            .unwrap();
        {
            let mut f = OpenOptions::new().append(true).open(&jsonl_path).unwrap();
            f.write_all(br#"{"op":"write","truncated":"#).unwrap();
        }
        let recovered = Arc::new(JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap());
        assert!(recovered.read("k1").await.unwrap().is_some());

        // 64-way contention on JsonlGitStore & SqliteWalStore
        let db_path = dir.path().join("contention.sqlite");
        let sqlite_store = Arc::new(SqliteWalStore::open(&db_path).unwrap());

        for target in [
            recovered as Arc<dyn BlackboardStore>,
            sqlite_store.clone() as Arc<dyn BlackboardStore>,
        ] {
            let mut set = JoinSet::new();
            for i in 0..64 {
                let st = Arc::clone(&target);
                set.spawn(async move {
                    let agent = AgentId::from_string(format!("worker-{i}"));
                    let claimed = st
                        .claim_intent(IntentClaim::new("hot-lock", agent.clone(), 60, None))
                        .await
                        .unwrap();
                    let ver = st
                        .write(BlackboardEntry::new(
                            "shared-counter",
                            BlackboardLayer::Working,
                            BlackboardEntryKind::Fact,
                            json!(i),
                            agent,
                        ))
                        .await
                        .unwrap();
                    (claimed, ver)
                });
            }

            let mut winners = 0usize;
            let mut versions = Vec::new();
            while let Some(res) = set.join_next().await {
                let (claimed, ver) = res.unwrap();
                if claimed {
                    winners += 1;
                }
                versions.push(ver);
            }
            assert_eq!(winners, 1);
            versions.sort();
            assert_eq!(versions, (1..=64).collect::<Vec<u64>>());
        }

        // Two independent SqliteWalStore handles on same WAL file
        let second_handle = SqliteWalStore::open(&db_path).unwrap();
        assert_eq!(
            second_handle.read("shared-counter").await.unwrap().unwrap().version,
            64
        );
    }

    #[tokio::test]
    async fn m04_jsonl_git_multi_handle_concurrent_contention() {
        let dir = TempDir::new().unwrap();
        let jsonl_path = dir.path().join("multi_handle.jsonl");

        let handles: Vec<Arc<JsonlGitStore>> = (0..4)
            .map(|_| Arc::new(JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap()))
            .collect();

        let mut set = JoinSet::new();
        for (h_idx, handle) in handles.iter().enumerate() {
            for t_idx in 0..8 {
                let st = Arc::clone(handle);
                set.spawn(async move {
                    let agent = AgentId::from_string(format!("h{h_idx}-w{t_idx}"));
                    let claimed = st
                        .claim_intent(IntentClaim::new("exclusive-slot", agent.clone(), 60, None))
                        .await
                        .unwrap();
                    let ver = st
                        .write(BlackboardEntry::new(
                            "multi-counter",
                            BlackboardLayer::Working,
                            BlackboardEntryKind::Fact,
                            json!({"handle": h_idx, "task": t_idx}),
                            agent,
                        ))
                        .await
                        .unwrap();
                    (claimed, ver)
                });
            }
        }

        let mut winners = 0usize;
        let mut versions = Vec::new();
        while let Some(res) = set.join_next().await {
            let (claimed, ver) = res.unwrap();
            if claimed {
                winners += 1;
            }
            versions.push(ver);
        }

        assert_eq!(winners, 1, "exactly one handle/task must win claim_intent");
        versions.sort();
        assert_eq!(versions, (1..=32).collect::<Vec<u64>>());
        assert!(lockfile_path_for(&jsonl_path).exists());

        let verifier = JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap();
        assert_eq!(
            verifier.read("multi-counter").await.unwrap().unwrap().version,
            32
        );
    }

    #[tokio::test]
    async fn m04_jsonl_delete_and_release_intent_preserve_memory_on_io_error() {
        let dir = TempDir::new().unwrap();
        let jsonl_path = dir.path().join("io_err.jsonl");
        let store = JsonlGitStore::open(JsonlGitConfig::new(&jsonl_path)).unwrap();
        let agent = AgentId::from_string("a1");

        // Write enough data so last_byte_len exceeds typical directory inode size (4096)
        // ensuring sync_jsonl_state returns early and append_jsonl_record hits the I/O failure.
        let payload = "x".repeat(8192);
        store
            .write(BlackboardEntry::new(
                "target-key",
                BlackboardLayer::Working,
                BlackboardEntryKind::Fact,
                json!(payload),
                agent.clone(),
            ))
            .await
            .unwrap();
        assert!(
            store
                .claim_intent(IntentClaim::new("target-lock", agent.clone(), 60, None))
                .await
                .unwrap()
        );

        let backup_bytes = std::fs::read(&jsonl_path).unwrap();
        std::fs::remove_file(&jsonl_path).unwrap();
        std::fs::create_dir(&jsonl_path).unwrap();

        assert!(store.delete("target-key", &agent).await.is_err());
        assert!(store.release_intent("target-lock", &agent).await.is_err());

        // Restore valid file and verify in-memory cache never diverged on error
        std::fs::remove_dir(&jsonl_path).unwrap();
        std::fs::write(&jsonl_path, backup_bytes).unwrap();

        assert!(store.read("target-key").await.unwrap().is_some());
        let intents = store.list_intents().await.unwrap();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].key, "target-lock");
    }

    struct BbLlm {
        requests: StdMutex<Vec<LlmRequest>>,
    }

    #[async_trait]
    impl LlmProvider for BbLlm {
        fn provider_id(&self) -> &str {
            "bb-mock"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            let turn = {
                let mut g = self.requests.lock().unwrap();
                g.push(request.clone());
                g.len()
            };
            match turn {
                1 => Ok(LlmResponse {
                    model: request.model,
                    content: "claiming and writing".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![
                        ToolCallSpec::new(
                            ToolCallId::from_string("c1"),
                            "bb_claim",
                            json!({"key": "file:main.rs"}),
                        ),
                        ToolCallSpec::new(
                            ToolCallId::from_string("c2"),
                            "bb_write",
                            json!({"key": "work/status", "layer": "working", "kind": "finding", "value": "found bug"}),
                        ),
                    ],
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::ToolCalls,
                    opaque_state: None,
                }),
                _ => Ok(LlmResponse {
                    model: request.model,
                    content: "done".to_owned(),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                }),
            }
        }
    }

    #[tokio::test]
    async fn m04_plugin_projection_and_blackboard_mutation_events() {
        let dir = TempDir::new().unwrap();
        let store: Arc<dyn BlackboardStore> =
            Arc::new(SqliteWalStore::open(dir.path().join("engine_bb.db")).unwrap());
        store
            .write(BlackboardEntry::new(
                "core/mission",
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!("verify invariants"),
                AgentId::from_string("orch"),
            ))
            .await
            .unwrap();

        let plugin = Arc::new(StateBlackboardPlugin::new(
            BlackboardPluginConfig::default(),
            Arc::clone(&store),
        ));
        let mut reg = ToolRegistry::new();
        let pm = Arc::new(PluginManager::new(2));
        pm.mount(plugin, &mut reg).unwrap();

        let llm = Arc::new(BbLlm {
            requests: StdMutex::new(Vec::new()),
        });
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            pm,
            Arc::new(StdRwLock::new(reg)),
        );

        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let ctx = ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("a1"),
            workspace_root: dir.path().to_path_buf(),
            work_dir: dir.path().to_path_buf(),
            session,
            event_log: log.clone(),
            blackboard: Arc::clone(&store),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        };

        let task = AgentTask {
            task_id: qioqio_core::TaskId::new(),
            prompt: "Update blackboard".to_owned(),
            role: "dev".to_owned(),
            static_system_prefix: "STATIC".to_owned(),
            model: "mock".to_owned(),
            budget: BudgetLimits::default(),
            metadata: BTreeMap::new(),
        };

        let outcome = engine.run(task, &ctx).await.unwrap();
        assert!(outcome.verified);

        let reqs = llm.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 2);
        let turn0_sys = reqs[0]
            .messages
            .iter()
            .find(|m| m.role == Role::System)
            .unwrap();
        assert!(turn0_sys.content.contains("core/mission"));
        let turn1_sys = reqs[1]
            .messages
            .iter()
            .find(|m| m.role == Role::System)
            .unwrap();
        assert!(turn1_sys.content.contains("work/status"));
        assert!(turn1_sys.content.contains("file:main.rs"));

        let events = log.all_events().await.unwrap();
        let mutations: Vec<BlackboardOp> = events
            .iter()
            .filter_map(|e| match &e.payload {
                EventPayload::BlackboardMutation { op, .. } => Some(*op),
                _ => None,
            })
            .collect();
        assert_eq!(
            mutations,
            vec![BlackboardOp::ClaimIntent, BlackboardOp::Write]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn m04_sqlite_wal_multi_handle_concurrent_open_and_claim() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("cold_concurrent.sqlite");
        let threads = 16usize;
        let open_barrier = Arc::new(std::sync::Barrier::new(threads));

        let mut join_handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let path = db_path.clone();
            let b = Arc::clone(&open_barrier);
            join_handles.push(std::thread::spawn(move || {
                b.wait();
                Arc::new(SqliteWalStore::open(&path).expect("concurrent cold-start open succeeds"))
            }));
        }

        let stores: Vec<Arc<SqliteWalStore>> = join_handles
            .into_iter()
            .map(|h| h.join().expect("open thread joins cleanly"))
            .collect();
        for store in &stores {
            assert_eq!(store.journal_mode().unwrap().to_lowercase(), "wal");
        }

        let async_barrier = Arc::new(tokio::sync::Barrier::new(threads));
        let mut set = JoinSet::new();
        for (idx, store) in stores.into_iter().enumerate() {
            let b = Arc::clone(&async_barrier);
            set.spawn(async move {
                b.wait().await;
                let agent = AgentId::from_string(format!("agent-{idx}"));
                let claimed = store
                    .claim_intent(IntentClaim::new("race-key", agent.clone(), 60, None))
                    .await
                    .expect("claim_intent succeeds");
                let ver = store
                    .write(BlackboardEntry::new(
                        "counter",
                        BlackboardLayer::Working,
                        BlackboardEntryKind::Fact,
                        json!(idx),
                        agent,
                    ))
                    .await
                    .expect("write succeeds");
                (claimed, ver)
            });
        }

        let mut winners = 0usize;
        let mut versions = Vec::with_capacity(threads);
        while let Some(res) = set.join_next().await {
            let (claimed, ver) = res.unwrap();
            if claimed {
                winners += 1;
            }
            versions.push(ver);
        }
        assert_eq!(winners, 1, "strictly one winner across 16 handles");
        versions.sort();
        assert_eq!(versions, (1..=16).collect::<Vec<u64>>());
    }

    #[tokio::test]
    async fn m04_auto_project_layers_filters_projected_layers_and_empty_skips_injection() {
        let store: Arc<dyn BlackboardStore> = Arc::new(qioqio_core::InMemoryBlackboardStore::new());
        store
            .write(BlackboardEntry::new(
                "core/k1",
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!("core_val"),
                AgentId::from_string("orch"),
            ))
            .await
            .unwrap();
        store
            .write(BlackboardEntry::new(
                "work/k2",
                BlackboardLayer::Working,
                BlackboardEntryKind::Fact,
                json!("work_val"),
                AgentId::from_string("orch"),
            ))
            .await
            .unwrap();
        store
            .write(BlackboardEntry::new(
                "arch/k3",
                BlackboardLayer::Archive,
                BlackboardEntryKind::Fact,
                json!("arch_val"),
                AgentId::from_string("orch"),
            ))
            .await
            .unwrap();
        store
            .claim_intent(IntentClaim::new(
                "file:main.rs",
                AgentId::from_string("worker"),
                120,
                Some("editing".to_owned()),
            ))
            .await
            .unwrap();

        let make_pctx = || {
            let log = Arc::new(InMemoryEventLog::new());
            let sess = Arc::new(DefaultSessionState::new(
                SessionId::new(),
                log.clone(),
                BudgetLimits::default(),
                Vec::new(),
            ));
            PluginContext {
                session_id: sess.session_id().clone(),
                agent_id: AgentId::from_string("worker"),
                executor_kind: qioqio_core::ExecutorKind::Native,
                workspace_root: PathBuf::from("."),
                work_dir: PathBuf::from("."),
                session: sess,
                event_log: log,
                blackboard: Arc::clone(&store),
                sandbox: None,
                sandbox_handle: None,
                metadata: BTreeMap::new(),
            }
        };

        let render_with_layers = |layers: Vec<BlackboardLayer>| {
            let store = Arc::clone(&store);
            let pctx = make_pctx();
            async move {
                let plugin = StateBlackboardPlugin::new(
                    BlackboardPluginConfig {
                        auto_project_layers: layers,
                        ..BlackboardPluginConfig::default()
                    },
                    store,
                );
                let mut messages = vec![ChatMessage::user("hi")];
                let mut mask = None;
                let pinned = Vec::new();
                let mut mctx = ModelHookContext {
                    step: 0,
                    static_system_prefix: "STATIC",
                    messages: &mut messages,
                    tools: &[],
                    visible_tool_mask: &mut mask,
                    pinned_constraints: &pinned,
                    role: "worker",
                };
                plugin.before_model(&pctx, &mut mctx).await.unwrap();
                messages
            }
        };

        // 1. Core only
        let core_only = render_with_layers(vec![BlackboardLayer::Core]).await;
        assert_eq!(core_only.len(), 2);
        assert!(core_only[0].content.contains("core/k1"));
        assert!(!core_only[0].content.contains("work/k2"));
        assert!(!core_only[0].content.contains("arch/k3"));

        // 2. Core + Working + Archive
        let all_layers = render_with_layers(vec![
            BlackboardLayer::Core,
            BlackboardLayer::Working,
            BlackboardLayer::Archive,
        ])
        .await;
        assert_eq!(all_layers.len(), 2);
        assert!(all_layers[0].content.contains("core/k1"));
        assert!(all_layers[0].content.contains("work/k2"));
        assert!(all_layers[0].content.contains("arch/k3"));

        // 3. Empty auto_project_layers -> no projection message injected at all
        let empty = render_with_layers(Vec::new()).await;
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].content, "hi");
    }
}
