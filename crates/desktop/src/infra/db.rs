//! Shared SQLite connection and lifecycle. Schema, workspace data and planning records
//! are separated into private modules; callers still use `DesktopDb`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use rusqlite::{Connection, params};

mod child_conversations;
mod live_views;
mod planning_records;
mod schema;
mod web_tabs;
mod workspace;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryAuditEntry {
    pub timestamp: String,
    pub operation: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DbStats {
    pub path_label: String,
    pub journal_mode: String,
    pub projects: usize,
    pub threads: usize,
    pub timeline_items: usize,
    pub diff_files: usize,
    pub recent_queries: Vec<QueryAuditEntry>,
}

/// Thread-safe SQLite store powered by workspace-unified `rusqlite` (bundled + WAL).
#[derive(Clone)]
pub struct DesktopDb {
    conn: Arc<Mutex<Connection>>,
    path_label: String,
}

impl DesktopDb {
    pub fn open_file(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed creating db dir {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed opening sqlite db at {}", path.display()))?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
            path_label: path.display().to_string(),
        };
        db.configure_and_migrate(true)?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed opening in-memory sqlite db")?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
            path_label: ":memory:".to_string(),
        };
        db.configure_and_migrate(false)?;
        Ok(db)
    }

    pub fn path_label(&self) -> &str {
        &self.path_label
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow!("sqlite connection mutex poisoned"))
    }

    fn record_audit(conn: &Connection, op: &str, detail: &str) {
        let ts = Utc::now().format("%H:%M:%S").to_string();
        let _ = conn.execute(
            "INSERT INTO query_audit (timestamp, operation, detail) VALUES (?1, ?2, ?3)",
            params![ts, op, detail],
        );
        let _ = conn.execute(
            "DELETE FROM query_audit WHERE id NOT IN (SELECT id FROM query_audit ORDER BY id DESC LIMIT 40)",
            [],
        );
    }

    pub fn reset_all(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute_batch(
            "DELETE FROM live_views; DELETE FROM web_tabs; DELETE FROM child_conversation_views; DELETE FROM diff_files; DELETE FROM timeline_items; DELETE FROM threads; DELETE FROM projects;",
        )?;
        Self::record_audit(&conn, "RESET", "Cleared all workspace tables");
        Ok(())
    }

    pub fn stats(&self) -> Result<DbStats> {
        let conn = self.lock_conn()?;
        let journal_mode: String =
            conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
        let projects: i64 = conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?;
        let threads: i64 = conn.query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))?;
        let timeline_items: i64 =
            conn.query_row("SELECT COUNT(*) FROM timeline_items", [], |r| r.get(0))?;
        let diff_files: i64 =
            conn.query_row("SELECT COUNT(*) FROM diff_files", [], |r| r.get(0))?;

        let mut stmt = conn.prepare(
            "SELECT timestamp, operation, detail FROM query_audit ORDER BY id DESC LIMIT 12",
        )?;
        let recent_queries = stmt
            .query_map([], |row| {
                Ok(QueryAuditEntry {
                    timestamp: row.get(0)?,
                    operation: row.get(1)?,
                    detail: row.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(DbStats {
            path_label: self.path_label.clone(),
            journal_mode,
            projects: projects as usize,
            threads: threads as usize,
            timeline_items: timeline_items as usize,
            diff_files: diff_files as usize,
            recent_queries,
        })
    }

    /// Async Tokio wrapper using `spawn_blocking` for background persistence.
    pub async fn open_or_fallback(path: PathBuf, in_memory: bool) -> Result<Self> {
        tokio::task::spawn_blocking(move || {
            if in_memory {
                Self::open_in_memory()
            } else {
                Self::open_file(&path).or_else(|_| Self::open_in_memory())
            }
        })
        .await
        .context("tokio spawn_blocking panicked")?
    }

    #[cfg(test)]
    pub(crate) fn inject_timeline_write_failure_for_test(&self) {
        let guard = self.conn.lock().expect("db conn lock");
        guard
            .execute_batch(
                "CREATE TRIGGER IF NOT EXISTS test_fail_timeline_insert \
                 BEFORE INSERT ON timeline_items BEGIN \
                 SELECT RAISE(ABORT, 'injected db write failure'); END;",
            )
            .expect("install timeline write failure trigger");
    }

    #[cfg(test)]
    pub(crate) fn clear_timeline_write_failure_for_test(&self) {
        let guard = self.conn.lock().expect("db conn lock");
        guard
            .execute_batch("DROP TRIGGER IF EXISTS test_fail_timeline_insert;")
            .expect("drop timeline write failure trigger");
    }
}

#[cfg(test)]
mod tests;
