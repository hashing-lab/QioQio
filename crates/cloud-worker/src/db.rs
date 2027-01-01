use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::auth::{constant_time_eq, generate_token, sha256_str, token_prefix};
use crate::error::{CloudWorkerError, CloudWorkerResult};
use crate::guard::validate_create_worker_request;
use crate::types::{
    ArtifactDirection, ArtifactRecord, ArtifactStatus, CreateWorkerRequest, LeaseRecord,
    OnCompleteMissionSpec, TaskKvRecord, TaskRecord, TaskStatus, TransferOp,
    TransferTicketRecord, WorkerRecord, WorkerStatus, WorkerWakeupConfig, now_unix_ms,
};

const SCHEMA_SQL: &str = r#"
PRAGMA busy_timeout = 5000;
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS workers (
    worker_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    capabilities_json TEXT NOT NULL,
    token_sha256 TEXT NOT NULL,
    token_prefix TEXT NOT NULL DEFAULT '',
    allow_path_token INTEGER NOT NULL DEFAULT 0,
    wakeup_config_json TEXT,
    last_seen_ms INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    revoked_at_ms INTEGER,
    status TEXT NOT NULL DEFAULT 'active'
);

CREATE TABLE IF NOT EXISTS tasks (
    task_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    prompt TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued',
    provenance TEXT NOT NULL DEFAULT 'untrusted',
    target_worker_id TEXT,
    required_tags_json TEXT NOT NULL DEFAULT '[]',
    priority INTEGER NOT NULL DEFAULT 50,
    attempt INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 3,
    progress_pct INTEGER NOT NULL DEFAULT 0,
    progress_note TEXT,
    last_claimed_worker_id TEXT,
    last_claim_token TEXT,
    payload_json TEXT NOT NULL DEFAULT '{}',
    result_json TEXT,
    error_text TEXT,
    on_complete_mission_json TEXT,
    enqueued_mission_id TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    completed_at_ms INTEGER
);

CREATE INDEX IF NOT EXISTS idx_tasks_status_prio ON tasks(status, priority DESC, created_at_ms ASC);

CREATE TABLE IF NOT EXISTS leases (
    lease_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL UNIQUE REFERENCES tasks(task_id) ON DELETE CASCADE,
    worker_id TEXT NOT NULL,
    claim_token TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    heartbeat_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_leases_expires ON leases(expires_at_ms);

CREATE TABLE IF NOT EXISTS artifacts (
    artifact_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(task_id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    direction TEXT NOT NULL,
    provenance TEXT NOT NULL DEFAULT 'untrusted',
    content_type TEXT NOT NULL DEFAULT 'application/octet-stream',
    sha256_hex TEXT NOT NULL,
    byte_len INTEGER NOT NULL,
    storage_rel_path TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'ready',
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_artifacts_task ON artifacts(task_id);

CREATE TABLE IF NOT EXISTS task_kv (
    task_id TEXT NOT NULL REFERENCES tasks(task_id) ON DELETE CASCADE,
    key TEXT NOT NULL,
    layer TEXT NOT NULL DEFAULT 'working',
    kind TEXT NOT NULL DEFAULT 'finding',
    value_json TEXT NOT NULL,
    author_worker_id TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (task_id, key)
);

CREATE TABLE IF NOT EXISTS transfer_tickets (
    ticket_id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL,
    artifact_id TEXT NOT NULL REFERENCES artifacts(artifact_id) ON DELETE CASCADE,
    task_id TEXT NOT NULL,
    worker_id TEXT NOT NULL,
    op TEXT NOT NULL,
    expected_sha256 TEXT,
    max_bytes INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    used_at_ms INTEGER
);

CREATE INDEX IF NOT EXISTS idx_tickets_expires ON transfer_tickets(expires_at_ms);
"#;

/// SQLite WAL store for Cloud Web Worker state, leases, artifacts, KV, and transfer tickets.
#[derive(Clone)]
pub struct CloudWorkerStore {
    conn: Arc<Mutex<Connection>>,
    data_dir: PathBuf,
    pub max_artifact_bytes: u64,
    pub max_task_artifact_bytes: u64,
    pub default_lease_secs: u64,
    pub ticket_ttl_secs: u64,
}

impl CloudWorkerStore {
    /// Opens or initializes `cloud-worker.db` under `data_dir` in WAL mode.
    pub fn open(data_dir: impl AsRef<Path>) -> CloudWorkerResult<Self> {
        let dir = data_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;
        std::fs::create_dir_all(dir.join("artifacts"))?;
        std::fs::create_dir_all(dir.join("tmp"))?;

        let db_path = dir.join("cloud-worker.db");
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(SCHEMA_SQL)?;
        let uv: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if uv > 1 {
            return Err(CloudWorkerError::InvalidInput(format!(
                "cloud-worker DB schema version {uv} is newer than supported version 1"
            )));
        }
        if uv < 1 {
            conn.execute_batch("PRAGMA user_version = 1;")?;
        }

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            data_dir: dir,
            max_artifact_bytes: crate::types::DEFAULT_MAX_ARTIFACT_BYTES,
            max_task_artifact_bytes: crate::types::DEFAULT_MAX_TASK_ARTIFACT_BYTES,
            default_lease_secs: crate::types::DEFAULT_LEASE_SECS,
            ticket_ttl_secs: crate::types::DEFAULT_TICKET_TTL_SECS,
        })
    }

    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    #[must_use]
    pub fn artifacts_root(&self) -> PathBuf {
        self.data_dir.join("artifacts")
    }

    #[must_use]
    pub fn tmp_root(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    pub(crate) fn lock_conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Registers a new worker, returning `(WorkerRecord, raw_worker_token)`.
    pub fn register_worker(
        &self,
        req: &CreateWorkerRequest,
    ) -> CloudWorkerResult<(WorkerRecord, String)> {
        let worker_id = req.worker_id.trim();
        if worker_id.is_empty()
            || !worker_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(CloudWorkerError::InvalidInput(
                "worker_id must be non-empty [A-Za-z0-9._-]".to_owned(),
            ));
        }
        validate_create_worker_request(req)?;

        let raw_token = generate_token("qqw_");
        let token_hash = sha256_str(&raw_token);
        let prefix = token_prefix(&raw_token);
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(worker_id)
            .to_owned();
        let caps_json = serde_json::to_string(&req.capabilities)?;
        let wakeup_json = req
            .wakeup_config
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let now_ms = now_unix_ms();

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: Option<String> = tx
            .query_row(
                "SELECT worker_id FROM workers WHERE worker_id = ?1",
                params![worker_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(CloudWorkerError::Conflict(format!(
                "worker '{worker_id}' already exists"
            )));
        }

        tx.execute(
            "INSERT INTO workers (
                worker_id, name, capabilities_json, token_sha256, token_prefix,
                allow_path_token, wakeup_config_json, last_seen_ms, created_at_ms, status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'active')",
            params![
                worker_id,
                name,
                caps_json,
                token_hash,
                prefix,
                i64::from(req.allow_path_token),
                wakeup_json,
                now_ms as i64,
                now_ms as i64,
            ],
        )?;
        let record = tx.query_row(
            "SELECT worker_id, name, capabilities_json, token_prefix, allow_path_token,
                    wakeup_config_json, last_seen_ms, created_at_ms, revoked_at_ms, status
             FROM workers WHERE worker_id = ?1",
            params![worker_id],
            row_to_worker,
        )?;
        tx.commit()?;
        Ok((record, raw_token))
    }

    /// Lists all registered workers.
    pub fn list_workers(&self) -> CloudWorkerResult<Vec<WorkerRecord>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT worker_id, name, capabilities_json, token_prefix, allow_path_token,
                    wakeup_config_json, last_seen_ms, created_at_ms, revoked_at_ms, status
             FROM workers ORDER BY created_at_ms ASC, worker_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_worker)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Fetches a single worker by ID.
    pub fn get_worker(&self, worker_id: &str) -> CloudWorkerResult<WorkerRecord> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT worker_id, name, capabilities_json, token_prefix, allow_path_token,
                    wakeup_config_json, last_seen_ms, created_at_ms, revoked_at_ms, status
             FROM workers WHERE worker_id = ?1",
            params![worker_id],
            row_to_worker,
        )
        .optional()?
        .ok_or_else(|| CloudWorkerError::NotFound(format!("worker '{worker_id}' not found")))
    }

    /// Revokes a worker immediately so its token is rejected.
    pub fn revoke_worker(&self, worker_id: &str) -> CloudWorkerResult<WorkerRecord> {
        let now_ms = now_unix_ms();
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE workers SET status = 'revoked', revoked_at_ms = ?2, token_sha256 = ''
             WHERE worker_id = ?1",
            params![worker_id, now_ms as i64],
        )?;
        if changed == 0 {
            return Err(CloudWorkerError::NotFound(format!(
                "worker '{worker_id}' not found"
            )));
        }
        let record = tx.query_row(
            "SELECT worker_id, name, capabilities_json, token_prefix, allow_path_token,
                    wakeup_config_json, last_seen_ms, created_at_ms, revoked_at_ms, status
             FROM workers WHERE worker_id = ?1",
            params![worker_id],
            row_to_worker,
        )?;
        tx.commit()?;
        Ok(record)
    }

    /// Rotates a worker's token (re-activating if revoked) and returns the new raw token once.
    pub fn rotate_worker_token(&self, worker_id: &str) -> CloudWorkerResult<(WorkerRecord, String)> {
        let raw_token = generate_token("qqw_");
        let token_hash = sha256_str(&raw_token);
        let prefix = token_prefix(&raw_token);
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE workers SET token_sha256 = ?2, token_prefix = ?3, status = 'active', revoked_at_ms = NULL
             WHERE worker_id = ?1",
            params![worker_id, token_hash, prefix],
        )?;
        if changed == 0 {
            return Err(CloudWorkerError::NotFound(format!(
                "worker '{worker_id}' not found"
            )));
        }
        let record = tx.query_row(
            "SELECT worker_id, name, capabilities_json, token_prefix, allow_path_token,
                    wakeup_config_json, last_seen_ms, created_at_ms, revoked_at_ms, status
             FROM workers WHERE worker_id = ?1",
            params![worker_id],
            row_to_worker,
        )?;
        tx.commit()?;
        Ok((record, raw_token))
    }

    /// Authenticates a worker token (from Bearer or `/w/{token}` path) using constant-time SHA-256 comparison.
    pub fn authenticate_worker(
        &self,
        raw_token: &str,
        via_path_token: bool,
    ) -> CloudWorkerResult<WorkerRecord> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Err(CloudWorkerError::Unauthorized(
                "missing worker token".to_owned(),
            ));
        }
        let candidate_hash = sha256_str(trimmed);
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT worker_id, name, capabilities_json, token_prefix, allow_path_token,
                    wakeup_config_json, last_seen_ms, created_at_ms, revoked_at_ms, status, token_sha256
             FROM workers WHERE status = 'active' AND token_sha256 != ''",
        )?;
        let mut rows = stmt.query([])?;
        let mut matched: Option<WorkerRecord> = None;
        while let Some(row) = rows.next()? {
            let stored_hash: String = row.get(10)?;
            if constant_time_eq(candidate_hash.as_bytes(), stored_hash.as_bytes()) {
                matched = Some(row_to_worker(row)?);
            }
        }
        let worker = matched.ok_or_else(|| {
            CloudWorkerError::Unauthorized("invalid or revoked worker token".to_owned())
        })?;
        if via_path_token && !worker.allow_path_token {
            return Err(CloudWorkerError::Unauthorized(
                "path-token authentication is disabled for this worker".to_owned(),
            ));
        }
        Ok(worker)
    }

    /// Counts queued tasks eligible for `worker` (for `worker_whoami`).
    pub fn count_pending_for_worker(&self, worker: &WorkerRecord) -> CloudWorkerResult<usize> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT target_worker_id, required_tags_json FROM tasks WHERE status = 'queued'",
        )?;
        let rows = stmt.query_map([], |r| {
            let target: Option<String> = r.get(0)?;
            let tags_json: String = r.get(1)?;
            Ok((target, tags_json))
        })?;
        let mut count = 0usize;
        for row in rows {
            let (target, tags_json) = row?;
            if let Some(t) = target
                && t != worker.worker_id
            {
                continue;
            }
            let req_tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
            if req_tags.iter().all(|t| worker.capabilities.contains(t)) {
                count += 1;
            }
        }
        Ok(count)
    }
}

pub(crate) fn row_to_worker(row: &Row<'_>) -> rusqlite::Result<WorkerRecord> {
    let caps_json: String = row.get(2)?;
    let wakeup_json: Option<String> = row.get(5)?;
    let last_seen_ms: i64 = row.get(6)?;
    let created_at_ms: i64 = row.get(7)?;
    let revoked_at_ms: Option<i64> = row.get(8)?;
    let status_str: String = row.get(9)?;
    let allow_path_i: i64 = row.get(4)?;

    let capabilities: Vec<String> = serde_json::from_str(&caps_json).unwrap_or_default();
    let wakeup_config: Option<WorkerWakeupConfig> =
        wakeup_json.and_then(|s| serde_json::from_str(&s).ok());

    Ok(WorkerRecord {
        worker_id: row.get(0)?,
        name: row.get(1)?,
        capabilities,
        token_prefix: row.get(3)?,
        allow_path_token: allow_path_i != 0,
        wakeup_config,
        last_seen_ms: u64::try_from(last_seen_ms).unwrap_or(0),
        created_at_ms: u64::try_from(created_at_ms).unwrap_or(0),
        revoked_at_ms: revoked_at_ms.and_then(|v| u64::try_from(v).ok()),
        status: WorkerStatus::from_db(&status_str),
    })
}

pub(crate) fn row_to_task(row: &Row<'_>) -> rusqlite::Result<TaskRecord> {
    let status_str: String = row.get(4)?;
    let req_tags_json: String = row.get(7)?;
    let payload_json: String = row.get(13)?;
    let result_json: Option<String> = row.get(14)?;
    let on_complete_json: Option<String> = row.get(16)?;
    let created_at_ms: i64 = row.get(18)?;
    let updated_at_ms: i64 = row.get(19)?;
    let completed_at_ms: Option<i64> = row.get(20)?;

    let required_tags: Vec<String> = serde_json::from_str(&req_tags_json).unwrap_or_default();
    let payload = serde_json::from_str(&payload_json).unwrap_or_else(|_| serde_json::json!({}));
    let result = result_json.and_then(|s| serde_json::from_str(&s).ok());
    let on_complete_mission: Option<OnCompleteMissionSpec> =
        on_complete_json.and_then(|s| serde_json::from_str(&s).ok());

    Ok(TaskRecord {
        task_id: row.get(0)?,
        kind: row.get(1)?,
        title: row.get(2)?,
        prompt: row.get(3)?,
        status: TaskStatus::from_db(&status_str),
        provenance: row.get(5)?,
        target_worker_id: row.get(6)?,
        required_tags,
        priority: row.get(8)?,
        attempt: row.get::<_, u32>(9)?,
        max_attempts: row.get::<_, u32>(10)?,
        progress_pct: row.get::<_, u32>(11)?,
        progress_note: row.get(12)?,
        payload,
        result,
        error_text: row.get(15)?,
        on_complete_mission,
        enqueued_mission_id: row.get(17)?,
        created_at_ms: u64::try_from(created_at_ms).unwrap_or(0),
        updated_at_ms: u64::try_from(updated_at_ms).unwrap_or(0),
        completed_at_ms: completed_at_ms.and_then(|v| u64::try_from(v).ok()),
    })
}

pub(crate) const TASK_SELECT_COLS: &str = "
    task_id, kind, title, prompt, status, provenance, target_worker_id,
    required_tags_json, priority, attempt, max_attempts, progress_pct, progress_note,
    payload_json, result_json, error_text, on_complete_mission_json, enqueued_mission_id,
    created_at_ms, updated_at_ms, completed_at_ms
";

pub(crate) fn row_to_lease(row: &Row<'_>) -> rusqlite::Result<LeaseRecord> {
    Ok(LeaseRecord {
        lease_id: row.get(0)?,
        task_id: row.get(1)?,
        worker_id: row.get(2)?,
        claim_token: row.get(3)?,
        expires_at_ms: u64::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
        heartbeat_at_ms: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
    })
}

pub(crate) fn row_to_artifact(row: &Row<'_>) -> rusqlite::Result<ArtifactRecord> {
    let dir_str: String = row.get(3)?;
    let status_str: String = row.get(9)?;
    Ok(ArtifactRecord {
        artifact_id: row.get(0)?,
        task_id: row.get(1)?,
        name: row.get(2)?,
        direction: ArtifactDirection::from_db(&dir_str),
        provenance: row.get(4)?,
        content_type: row.get(5)?,
        sha256_hex: row.get(6)?,
        byte_len: u64::try_from(row.get::<_, i64>(7)?).unwrap_or(0),
        storage_rel_path: row.get(8)?,
        status: ArtifactStatus::from_db(&status_str),
        created_at_ms: u64::try_from(row.get::<_, i64>(10)?).unwrap_or(0),
    })
}

pub(crate) fn row_to_kv(row: &Row<'_>) -> rusqlite::Result<TaskKvRecord> {
    let val_str: String = row.get(4)?;
    let value = serde_json::from_str(&val_str).unwrap_or(serde_json::Value::Null);
    Ok(TaskKvRecord {
        task_id: row.get(0)?,
        key: row.get(1)?,
        layer: row.get(2)?,
        kind: row.get(3)?,
        value,
        author_worker_id: row.get(5)?,
        updated_at_ms: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
    })
}

pub(crate) fn row_to_ticket(row: &Row<'_>) -> rusqlite::Result<TransferTicketRecord> {
    let op_str: String = row.get(5)?;
    let used_at: Option<i64> = row.get(9)?;
    Ok(TransferTicketRecord {
        ticket_id: row.get(0)?,
        token_hash: row.get(1)?,
        artifact_id: row.get(2)?,
        task_id: row.get(3)?,
        worker_id: row.get(4)?,
        op: TransferOp::from_db(&op_str),
        expected_sha256: row.get(6)?,
        max_bytes: u64::try_from(row.get::<_, i64>(7)?).unwrap_or(0),
        expires_at_ms: u64::try_from(row.get::<_, i64>(8)?).unwrap_or(0),
        used_at_ms: used_at.and_then(|v| u64::try_from(v).ok()),
    })
}
