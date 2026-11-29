use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardQuery,
    BlackboardStore, CoreError, CoreResult, IntentClaim,
};
use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;

use crate::error::PluginResult;

use super::types::clamp_intent_lease_secs;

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

pub(crate) fn layer_to_str(layer: BlackboardLayer) -> (&'static str, i64) {
    match layer {
        BlackboardLayer::Core => ("core", 0),
        BlackboardLayer::Working => ("working", 1),
        BlackboardLayer::Archive => ("archive", 2),
    }
}

pub(crate) fn str_to_layer(s: &str) -> CoreResult<BlackboardLayer> {
    match s {
        "core" => Ok(BlackboardLayer::Core),
        "working" => Ok(BlackboardLayer::Working),
        "archive" => Ok(BlackboardLayer::Archive),
        other => Err(CoreError::Blackboard(format!(
            "unknown blackboard layer '{other}'"
        ))),
    }
}

pub(crate) fn kind_to_str(kind: BlackboardEntryKind) -> &'static str {
    match kind {
        BlackboardEntryKind::Fact => "fact",
        BlackboardEntryKind::Intent => "intent",
        BlackboardEntryKind::Hint => "hint",
        BlackboardEntryKind::Finding => "finding",
    }
}

pub(crate) fn str_to_kind(s: &str) -> CoreResult<BlackboardEntryKind> {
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
    // Every row passes through here before any expiry check: a lease written before the clamp
    // existed (or by another writer) is sanitized on load instead of poisoning the connection.
    let lease_secs = clamp_intent_lease_secs(u64::try_from(lease_i).unwrap_or(0));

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
            let lease_i = i64::try_from(clamp_intent_lease_secs(claim.lease_secs))
                .unwrap_or(i64::MAX);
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
