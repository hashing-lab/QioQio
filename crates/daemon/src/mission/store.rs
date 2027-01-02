//! SQLite WAL Mission Queue store (`missions`, `mission_units`, `mission_events`).
//!
//! All state mutations execute inside `BEGIN IMMEDIATE` transactions.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::{DaemonError, DaemonResult};

use super::{
    CloudWorkerTaskSummary, EnqueueMissionRequest, EnqueueUnitRequest, MissionEventRecord,
    MissionQueueConfig, MissionRecord, MissionStatus, MissionSummarySnapshot, MissionUnitRecord,
    UnitStatus, mission_status_from_str, mission_status_to_str, now_ms, unit_status_from_str,
    unit_status_to_str,
};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS missions (
    mission_id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    status TEXT NOT NULL,
    scenario_profile TEXT NOT NULL,
    workdir TEXT NOT NULL,
    max_slots INTEGER NOT NULL DEFAULT 2,
    mission_token_budget INTEGER NOT NULL DEFAULT 0,
    mission_wall_budget_secs INTEGER NOT NULL DEFAULT 0,
    tokens_used INTEGER NOT NULL DEFAULT 0,
    wall_secs_used INTEGER NOT NULL DEFAULT 0,
    advisor_session_id TEXT,
    provenance TEXT NOT NULL DEFAULT 'local',
    source_cloud_task_id TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_missions_source_cloud_task
    ON missions(source_cloud_task_id)
    WHERE source_cloud_task_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS mission_units (
    unit_id TEXT PRIMARY KEY,
    mission_id TEXT NOT NULL REFERENCES missions(mission_id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    prompt TEXT NOT NULL,
    status TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 50,
    resource_lock TEXT,
    vantage TEXT,
    epoch INTEGER NOT NULL DEFAULT 1,
    session_id TEXT,
    session_dir TEXT,
    events_log_path TEXT,
    head_event_id TEXT,
    radix_state_path TEXT,
    unit_token_budget INTEGER NOT NULL DEFAULT 0,
    unit_wall_budget_secs INTEGER NOT NULL DEFAULT 0,
    tokens_used INTEGER NOT NULL DEFAULT 0,
    wall_secs_used INTEGER NOT NULL DEFAULT 0,
    epoch_tokens_used INTEGER NOT NULL DEFAULT 0,
    epoch_wall_secs_used INTEGER NOT NULL DEFAULT 0,
    verified_findings INTEGER NOT NULL DEFAULT 0,
    candidate_findings INTEGER NOT NULL DEFAULT 0,
    pending_steer TEXT,
    release_lock_on_pause INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mission_units_ready
    ON mission_units(mission_id, status, priority DESC, created_at_ms ASC);

CREATE TABLE IF NOT EXISTS mission_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    mission_id TEXT NOT NULL REFERENCES missions(mission_id) ON DELETE CASCADE,
    unit_id TEXT,
    event_kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mission_events_mission_seq
    ON mission_events(mission_id, seq ASC);
"#;

/// Outcome of an atomic [`MissionQueueStore::debit_budget`] transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BudgetDebitOutcome {
    pub unit_exceeded: bool,
    pub mission_exceeded: bool,
    pub unit_status: UnitStatus,
    pub mission_status: MissionStatus,
    pub mission_tokens_used: u64,
    pub mission_wall_secs_used: u64,
}

/// Thread-safe SQLite WAL store backing the `qioqiod` Mission Queue.
#[derive(Clone)]
pub struct MissionQueueStore {
    db_path: PathBuf,
    sessions_root_dir: Option<PathBuf>,
    conn: Arc<Mutex<Connection>>,
}

impl std::fmt::Debug for MissionQueueStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MissionQueueStore")
            .field("db_path", &self.db_path)
            .finish()
    }
}

fn sql_err(err: rusqlite::Error) -> DaemonError {
    DaemonError::Backend(format!("mission sqlite error: {err}"))
}

impl MissionQueueStore {
    /// Opens (or initializes) a SQLite WAL Mission Queue database at `db_path`.
    pub fn open(db_path: impl AsRef<Path>) -> DaemonResult<Self> {
        Self::open_with_config(MissionQueueConfig::new(db_path.as_ref()))
    }

    /// Opens (or initializes) a SQLite WAL Mission Queue database from [`MissionQueueConfig`].
    pub fn open_with_config(config: MissionQueueConfig) -> DaemonResult<Self> {
        if let Some(parent) = config.db_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&config.db_path).map_err(sql_err)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA user_version = 1;",
        )
        .map_err(sql_err)?;
        conn.execute_batch(SCHEMA_SQL).map_err(sql_err)?;
        Self::ensure_unit_epoch_columns(&conn)?;

        Ok(Self {
            db_path: config.db_path,
            sessions_root_dir: config.sessions_root_dir,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    #[must_use]
    pub fn sessions_root_dir(&self) -> PathBuf {
        self.sessions_root_dir.clone().unwrap_or_else(|| {
            self.db_path
                .parent()
                .map(|p| p.join("mission-sessions"))
                .unwrap_or_else(|| std::env::temp_dir().join("qioqio-mission-sessions"))
        })
    }

    fn ensure_unit_epoch_columns(conn: &Connection) -> DaemonResult<()> {
        let mut stmt = conn
            .prepare("PRAGMA table_info(mission_units)")
            .map_err(sql_err)?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(sql_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_err)?;
        if !cols.iter().any(|c| c == "epoch_tokens_used") {
            conn.execute_batch(
                "ALTER TABLE mission_units ADD COLUMN epoch_tokens_used INTEGER NOT NULL DEFAULT 0;",
            )
            .map_err(sql_err)?;
        }
        if !cols.iter().any(|c| c == "epoch_wall_secs_used") {
            conn.execute_batch(
                "ALTER TABLE mission_units ADD COLUMN epoch_wall_secs_used INTEGER NOT NULL DEFAULT 0;",
            )
            .map_err(sql_err)?;
        }
        Ok(())
    }

    fn with_immediate_tx<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> DaemonResult<T>,
    ) -> DaemonResult<T> {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| DaemonError::Backend("mission sqlite mutex poisoned".to_owned()))?;
        let tx = guard
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_err)?;
        let out = f(&tx)?;
        tx.commit().map_err(sql_err)?;
        Ok(out)
    }

    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> DaemonResult<T>) -> DaemonResult<T> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| DaemonError::Backend("mission sqlite mutex poisoned".to_owned()))?;
        f(&guard)
    }

    fn append_event_tx(
        tx: &Transaction<'_>,
        mission_id: &str,
        unit_id: Option<&str>,
        event_kind: &str,
        payload: &Value,
        ts: u64,
    ) -> DaemonResult<()> {
        let encoded = serde_json::to_string(payload)?;
        tx.execute(
            "INSERT INTO mission_events (mission_id, unit_id, event_kind, payload_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![mission_id, unit_id, event_kind, encoded, i64::try_from(ts).unwrap_or(i64::MAX)],
        )
        .map_err(sql_err)?;
        Ok(())
    }

    fn read_mission_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MissionRecord> {
        let status_str: String = row.get(2)?;
        Ok(MissionRecord {
            mission_id: row.get(0)?,
            title: row.get(1)?,
            status: mission_status_from_str(&status_str),
            scenario_profile: row.get(3)?,
            workdir: row.get(4)?,
            max_slots: usize::try_from(row.get::<_, i64>(5)?.max(1)).unwrap_or(2),
            mission_token_budget: u64::try_from(row.get::<_, i64>(6)?.max(0)).unwrap_or(0),
            mission_wall_budget_secs: u64::try_from(row.get::<_, i64>(7)?.max(0)).unwrap_or(0),
            tokens_used: u64::try_from(row.get::<_, i64>(8)?.max(0)).unwrap_or(0),
            wall_secs_used: u64::try_from(row.get::<_, i64>(9)?.max(0)).unwrap_or(0),
            advisor_session_id: row.get(10)?,
            provenance: row.get(11)?,
            source_cloud_task_id: row.get(12)?,
            created_at_ms: u64::try_from(row.get::<_, i64>(13)?.max(0)).unwrap_or(0),
            updated_at_ms: u64::try_from(row.get::<_, i64>(14)?.max(0)).unwrap_or(0),
        })
    }

    fn read_unit_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MissionUnitRecord> {
        let status_str: String = row.get(4)?;
        Ok(MissionUnitRecord {
            unit_id: row.get(0)?,
            mission_id: row.get(1)?,
            title: row.get(2)?,
            prompt: row.get(3)?,
            status: unit_status_from_str(&status_str),
            priority: row.get::<_, i32>(5)?,
            resource_lock: row.get(6)?,
            vantage: row.get(7)?,
            epoch: u32::try_from(row.get::<_, i64>(8)?.max(1)).unwrap_or(1),
            session_id: row.get(9)?,
            session_dir: row.get(10)?,
            events_log_path: row.get(11)?,
            head_event_id: row.get(12)?,
            radix_state_path: row.get(13)?,
            unit_token_budget: u64::try_from(row.get::<_, i64>(14)?.max(0)).unwrap_or(0),
            unit_wall_budget_secs: u64::try_from(row.get::<_, i64>(15)?.max(0)).unwrap_or(0),
            tokens_used: u64::try_from(row.get::<_, i64>(16)?.max(0)).unwrap_or(0),
            wall_secs_used: u64::try_from(row.get::<_, i64>(17)?.max(0)).unwrap_or(0),
            epoch_tokens_used: u64::try_from(row.get::<_, i64>(18)?.max(0)).unwrap_or(0),
            epoch_wall_secs_used: u64::try_from(row.get::<_, i64>(19)?.max(0)).unwrap_or(0),
            verified_findings: usize::try_from(row.get::<_, i64>(20)?.max(0)).unwrap_or(0),
            candidate_findings: usize::try_from(row.get::<_, i64>(21)?.max(0)).unwrap_or(0),
            pending_steer: row.get(22)?,
            release_lock_on_pause: row.get::<_, i64>(23)? != 0,
            created_at_ms: u64::try_from(row.get::<_, i64>(24)?.max(0)).unwrap_or(0),
            updated_at_ms: u64::try_from(row.get::<_, i64>(25)?.max(0)).unwrap_or(0),
        })
    }

    fn fetch_mission_tx(tx: &Connection, mission_id: &str) -> DaemonResult<Option<MissionRecord>> {
        tx.query_row(
            "SELECT mission_id, title, status, scenario_profile, workdir, max_slots,
                    mission_token_budget, mission_wall_budget_secs, tokens_used, wall_secs_used,
                    advisor_session_id, provenance, source_cloud_task_id, created_at_ms, updated_at_ms
             FROM missions WHERE mission_id = ?1",
            params![mission_id],
            Self::read_mission_row,
        )
        .optional()
        .map_err(sql_err)
    }

    fn fetch_unit_tx(tx: &Connection, unit_id: &str) -> DaemonResult<Option<MissionUnitRecord>> {
        tx.query_row(
            "SELECT unit_id, mission_id, title, prompt, status, priority, resource_lock, vantage,
                    epoch, session_id, session_dir, events_log_path, head_event_id, radix_state_path,
                    unit_token_budget, unit_wall_budget_secs, tokens_used, wall_secs_used,
                    epoch_tokens_used, epoch_wall_secs_used,
                    verified_findings, candidate_findings, pending_steer, release_lock_on_pause,
                    created_at_ms, updated_at_ms
             FROM mission_units WHERE unit_id = ?1",
            params![unit_id],
            Self::read_unit_row,
        )
        .optional()
        .map_err(sql_err)
    }

    fn list_units_conn(conn: &Connection, mission_id: &str) -> DaemonResult<Vec<MissionUnitRecord>> {
        let mut stmt = conn
            .prepare(
                "SELECT unit_id, mission_id, title, prompt, status, priority, resource_lock, vantage,
                        epoch, session_id, session_dir, events_log_path, head_event_id, radix_state_path,
                        unit_token_budget, unit_wall_budget_secs, tokens_used, wall_secs_used,
                        epoch_tokens_used, epoch_wall_secs_used,
                        verified_findings, candidate_findings, pending_steer, release_lock_on_pause,
                        created_at_ms, updated_at_ms
                 FROM mission_units WHERE mission_id = ?1
                 ORDER BY priority DESC, created_at_ms ASC",
            )
            .map_err(sql_err)?;
        let rows = stmt
            .query_map(params![mission_id], Self::read_unit_row)
            .map_err(sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sql_err)?);
        }
        Ok(out)
    }

    /// Atomically enqueues a Mission (idempotent on `source_cloud_task_id`) and its initial units.
    pub fn enqueue_mission(
        &self,
        req: EnqueueMissionRequest,
    ) -> DaemonResult<(MissionRecord, Vec<MissionUnitRecord>)> {
        self.with_immediate_tx(|tx| {
            if let Some(cloud_task_id) = req
                .source_cloud_task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(existing_id) = tx
                    .query_row(
                        "SELECT mission_id FROM missions WHERE source_cloud_task_id = ?1",
                        params![cloud_task_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(sql_err)?
            {
                let mission = Self::fetch_mission_tx(tx, &existing_id)?
                    .ok_or_else(|| DaemonError::Backend("missing existing mission".to_owned()))?;
                let units = Self::list_units_conn(tx, &existing_id)?;
                return Ok((mission, units));
            }

            let ts = now_ms();
            let mission_id = req
                .mission_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("mission-{}", Uuid::new_v4()));
            let max_slots = req.max_slots.clamp(1, 8);
            let provenance = req
                .provenance
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("local")
                .to_owned();
            let source_cloud = req
                .source_cloud_task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let initial_status = MissionStatus::Pending;

            tx.execute(
                "INSERT INTO missions (
                    mission_id, title, status, scenario_profile, workdir, max_slots,
                    mission_token_budget, mission_wall_budget_secs, tokens_used, wall_secs_used,
                    advisor_session_id, provenance, source_cloud_task_id, created_at_ms, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, 0, ?9, ?10, ?11, ?12, ?12)",
                params![
                    mission_id,
                    req.title,
                    mission_status_to_str(initial_status),
                    req.scenario_profile,
                    req.workdir,
                    i64::try_from(max_slots).unwrap_or(2),
                    i64::try_from(req.mission_token_budget).unwrap_or(i64::MAX),
                    i64::try_from(req.mission_wall_budget_secs).unwrap_or(i64::MAX),
                    req.advisor_session_id,
                    provenance,
                    source_cloud,
                    i64::try_from(ts).unwrap_or(i64::MAX),
                ],
            )
            .map_err(sql_err)?;

            Self::append_event_tx(
                tx,
                &mission_id,
                None,
                "enqueued",
                &json!({
                    "title": req.title,
                    "max_slots": max_slots,
                    "provenance": provenance,
                    "source_cloud_task_id": source_cloud,
                }),
                ts,
            )?;

            let mut inserted_units = Vec::with_capacity(req.units.len());
            for (idx, unit_req) in req.units.into_iter().enumerate() {
                let unit = Self::insert_unit_tx(tx, &mission_id, unit_req, ts + idx as u64)?;
                inserted_units.push(unit);
            }

            let mission = Self::fetch_mission_tx(tx, &mission_id)?
                .ok_or_else(|| DaemonError::Backend("inserted mission missing".to_owned()))?;
            Ok((mission, inserted_units))
        })
    }

    fn insert_unit_tx(
        tx: &Transaction<'_>,
        mission_id: &str,
        req: EnqueueUnitRequest,
        ts: u64,
    ) -> DaemonResult<MissionUnitRecord> {
        let unit_id = req
            .unit_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("unit-{}", Uuid::new_v4()));
        let resource_lock = req
            .resource_lock
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let vantage = req
            .vantage
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        tx.execute(
            "INSERT INTO mission_units (
                unit_id, mission_id, title, prompt, status, priority, resource_lock, vantage,
                epoch, unit_token_budget, unit_wall_budget_secs, created_at_ms, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6, ?7, 1, ?8, ?9, ?10, ?10)",
            params![
                unit_id,
                mission_id,
                req.title,
                req.prompt,
                req.priority,
                resource_lock,
                vantage,
                i64::try_from(req.unit_token_budget).unwrap_or(i64::MAX),
                i64::try_from(req.unit_wall_budget_secs).unwrap_or(i64::MAX),
                i64::try_from(ts).unwrap_or(i64::MAX),
            ],
        )
        .map_err(sql_err)?;

        Self::append_event_tx(
            tx,
            mission_id,
            Some(&unit_id),
            "enqueued",
            &json!({
                "title": req.title,
                "priority": req.priority,
                "resource_lock": resource_lock,
                "vantage": vantage,
            }),
            ts,
        )?;

        Self::fetch_unit_tx(tx, &unit_id)?
            .ok_or_else(|| DaemonError::Backend("inserted unit missing".to_owned()))
    }

    /// Atomically enqueues a single unit onto an existing Mission.
    pub fn enqueue_unit(
        &self,
        mission_id: &str,
        req: EnqueueUnitRequest,
    ) -> DaemonResult<MissionUnitRecord> {
        self.with_immediate_tx(|tx| {
            let mission = Self::fetch_mission_tx(tx, mission_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission '{mission_id}' not found"))
            })?;
            if matches!(mission.status, MissionStatus::Cancelled | MissionStatus::Failed) {
                return Err(DaemonError::Backend(format!(
                    "cannot enqueue unit into terminal mission '{mission_id}' ({:?})",
                    mission.status
                )));
            }
            let ts = now_ms();
            let unit = Self::insert_unit_tx(tx, mission_id, req, ts)?;
            if mission.status == MissionStatus::Completed {
                tx.execute(
                    "UPDATE missions SET status = 'running', updated_at_ms = ?2 WHERE mission_id = ?1",
                    params![mission_id, i64::try_from(ts).unwrap_or(i64::MAX)],
                )
                .map_err(sql_err)?;
            }
            Ok(unit)
        })
    }

    /// Atomically claims the highest-priority ready unit (`queued | suspended`) whose
    /// `resource_lock` is `NULL` or not held by any `running` or hot-`paused` unit.
    pub fn claim_next_ready_unit(&self, mission_id: &str) -> DaemonResult<Option<MissionUnitRecord>> {
        self.with_immediate_tx(|tx| {
            let Some(mission) = Self::fetch_mission_tx(tx, mission_id)? else {
                return Err(DaemonError::InvalidTarget(format!(
                    "mission '{mission_id}' not found"
                )));
            };
            if !matches!(mission.status, MissionStatus::Pending | MissionStatus::Running) {
                return Ok(None);
            }
            if Self::is_mission_budget_exceeded(&mission) {
                return Ok(None);
            }

            let active_slots_held: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM mission_units
                     WHERE mission_id = ?1
                       AND (
                           status = 'running'
                           OR (status = 'paused' AND release_lock_on_pause = 0 AND session_id IS NOT NULL)
                       )",
                    params![mission_id],
                    |r| r.get(0),
                )
                .map_err(sql_err)?;
            if usize::try_from(active_slots_held).unwrap_or(usize::MAX) >= mission.max_slots {
                return Ok(None);
            }

            let candidate_id: Option<String> = tx
                .query_row(
                    "SELECT u.unit_id
                     FROM mission_units u
                     WHERE u.mission_id = ?1
                       AND (u.status = 'queued' OR (u.status = 'suspended' AND u.release_lock_on_pause = 0))
                       AND (
                           u.resource_lock IS NULL
                           OR u.resource_lock NOT IN (
                               SELECT h.resource_lock
                               FROM mission_units h
                               WHERE h.mission_id = ?1
                                 AND h.resource_lock IS NOT NULL
                                 AND (
                                     h.status = 'running'
                                     OR (h.status = 'paused' AND h.release_lock_on_pause = 0)
                                 )
                           )
                       )
                     ORDER BY u.priority DESC, u.created_at_ms ASC
                     LIMIT 1",
                    params![mission_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sql_err)?;

            let Some(unit_id) = candidate_id else {
                return Ok(None);
            };

            let ts = now_ms();
            let ts_i64 = i64::try_from(ts).unwrap_or(i64::MAX);
            tx.execute(
                "UPDATE mission_units
                 SET status = 'running', release_lock_on_pause = 0, updated_at_ms = ?2
                 WHERE unit_id = ?1",
                params![unit_id, ts_i64],
            )
            .map_err(sql_err)?;

            if mission.status == MissionStatus::Pending {
                tx.execute(
                    "UPDATE missions SET status = 'running', updated_at_ms = ?2 WHERE mission_id = ?1",
                    params![mission_id, ts_i64],
                )
                .map_err(sql_err)?;
            }

            Self::append_event_tx(
                tx,
                mission_id,
                Some(&unit_id),
                "dispatched",
                &json!({ "status": "running" }),
                ts,
            )?;

            Self::fetch_unit_tx(tx, &unit_id)
        })
    }

    /// Transitions a unit's status inside `BEGIN IMMEDIATE` and appends an audit event.
    pub fn transition_unit(
        &self,
        unit_id: &str,
        to_status: UnitStatus,
        release_lock_on_pause: bool,
        event_kind: &str,
        payload: Value,
    ) -> DaemonResult<MissionUnitRecord> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            let ts = now_ms();
            tx.execute(
                "UPDATE mission_units
                 SET status = ?2, release_lock_on_pause = ?3, updated_at_ms = ?4
                 WHERE unit_id = ?1",
                params![
                    unit_id,
                    unit_status_to_str(to_status),
                    i64::from(release_lock_on_pause),
                    i64::try_from(ts).unwrap_or(i64::MAX),
                ],
            )
            .map_err(sql_err)?;
            Self::append_event_tx(
                tx,
                &existing.mission_id,
                Some(unit_id),
                event_kind,
                &payload,
                ts,
            )?;
            Self::fetch_unit_tx(tx, unit_id)?
                .ok_or_else(|| DaemonError::Backend("updated unit missing".to_owned()))
        })
    }

    /// Marks a `Suspended` or `BudgetExhausted` unit as `queued` (`release_lock_on_pause = 0`) so
    /// `claim_next_ready_unit` dispatches it only when `max_slots` and `resource_lock` permit
    /// (preserving lineage paths).
    pub fn prepare_unit_for_resume(&self, unit_id: &str) -> DaemonResult<MissionUnitRecord> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            let ts = now_ms();
            let next_status = match existing.status {
                UnitStatus::Suspended | UnitStatus::BudgetExhausted => "queued",
                other => unit_status_to_str(other),
            };
            if existing.status == UnitStatus::BudgetExhausted {
                tx.execute(
                    "UPDATE mission_units
                     SET status = ?2, release_lock_on_pause = 0,
                         epoch_tokens_used = 0, epoch_wall_secs_used = 0,
                         updated_at_ms = ?3
                     WHERE unit_id = ?1",
                    params![unit_id, next_status, i64::try_from(ts).unwrap_or(i64::MAX)],
                )
                .map_err(sql_err)?;
            } else {
                tx.execute(
                    "UPDATE mission_units
                     SET status = ?2, release_lock_on_pause = 0, updated_at_ms = ?3
                     WHERE unit_id = ?1",
                    params![unit_id, next_status, i64::try_from(ts).unwrap_or(i64::MAX)],
                )
                .map_err(sql_err)?;
            }
            Self::fetch_unit_tx(tx, unit_id)?
                .ok_or_else(|| DaemonError::Backend("resumed unit missing".to_owned()))
        })
    }

    /// Extends Tier 1 per-unit budget and re-queues a `BudgetExhausted` unit.
    pub fn extend_unit_budget(
        &self,
        unit_id: &str,
        additional_tokens: u64,
        additional_wall_secs: u64,
    ) -> DaemonResult<MissionUnitRecord> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            let ts = now_ms();
            let ts_i64 = i64::try_from(ts).unwrap_or(i64::MAX);
            let add_tok = i64::try_from(additional_tokens).unwrap_or(i64::MAX);
            let add_wall = i64::try_from(additional_wall_secs).unwrap_or(i64::MAX);
            let next_status = if existing.status == UnitStatus::BudgetExhausted {
                "queued"
            } else {
                unit_status_to_str(existing.status)
            };
            tx.execute(
                "UPDATE mission_units
                 SET unit_token_budget = CASE WHEN unit_token_budget > 0 THEN unit_token_budget + ?2 ELSE ?2 END,
                     unit_wall_budget_secs = CASE WHEN unit_wall_budget_secs > 0 THEN unit_wall_budget_secs + ?3 ELSE ?3 END,
                     status = ?4,
                     release_lock_on_pause = 0,
                     updated_at_ms = ?5
                 WHERE unit_id = ?1",
                params![unit_id, add_tok, add_wall, next_status, ts_i64],
            )
            .map_err(sql_err)?;
            Self::append_event_tx(
                tx,
                &existing.mission_id,
                Some(unit_id),
                "resumed",
                &json!({
                    "action": "extend_unit_budget",
                    "additional_tokens": additional_tokens,
                    "additional_wall_secs": additional_wall_secs,
                }),
                ts,
            )?;
            Self::fetch_unit_tx(tx, unit_id)?
                .ok_or_else(|| DaemonError::Backend("extended unit missing".to_owned()))
        })
    }

    /// Transitions a mission's status inside `BEGIN IMMEDIATE` and appends an audit event.
    pub fn transition_mission(
        &self,
        mission_id: &str,
        to_status: MissionStatus,
        event_kind: &str,
        payload: Value,
    ) -> DaemonResult<MissionRecord> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_mission_tx(tx, mission_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission '{mission_id}' not found"))
            })?;
            let is_terminal = matches!(
                existing.status,
                MissionStatus::Completed | MissionStatus::Failed | MissionStatus::Cancelled
            );
            if is_terminal && existing.status != to_status {
                return Err(DaemonError::InvalidTarget(format!(
                    "cannot transition terminal mission '{mission_id}' from {:?} to {:?}",
                    existing.status, to_status
                )));
            }
            let ts = now_ms();
            tx.execute(
                "UPDATE missions SET status = ?2, updated_at_ms = ?3 WHERE mission_id = ?1",
                params![
                    mission_id,
                    mission_status_to_str(to_status),
                    i64::try_from(ts).unwrap_or(i64::MAX),
                ],
            )
            .map_err(sql_err)?;
            Self::append_event_tx(tx, mission_id, None, event_kind, &payload, ts)?;
            Self::fetch_mission_tx(tx, mission_id)?
                .ok_or_else(|| DaemonError::Backend("updated mission missing".to_owned()))
        })
    }

    /// Records persisted session lineage pointers on a unit inside `BEGIN IMMEDIATE`.
    pub fn checkpoint_unit(
        &self,
        unit_id: &str,
        session_id: Option<&str>,
        session_dir: Option<&str>,
        events_log_path: Option<&str>,
        head_event_id: Option<&str>,
        radix_state_path: Option<&str>,
    ) -> DaemonResult<MissionUnitRecord> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            let ts = now_ms();
            tx.execute(
                "UPDATE mission_units
                 SET session_id = COALESCE(?2, session_id),
                     session_dir = COALESCE(?3, session_dir),
                     events_log_path = COALESCE(?4, events_log_path),
                     head_event_id = COALESCE(?5, head_event_id),
                     radix_state_path = COALESCE(?6, radix_state_path),
                     updated_at_ms = ?7
                 WHERE unit_id = ?1",
                params![
                    unit_id,
                    session_id,
                    session_dir,
                    events_log_path,
                    head_event_id,
                    radix_state_path,
                    i64::try_from(ts).unwrap_or(i64::MAX),
                ],
            )
            .map_err(sql_err)?;
            let _ = existing;
            Self::fetch_unit_tx(tx, unit_id)?
                .ok_or_else(|| DaemonError::Backend("checkpointed unit missing".to_owned()))
        })
    }

    fn is_unit_budget_exceeded(unit: &MissionUnitRecord) -> bool {
        (unit.unit_token_budget > 0 && unit.epoch_tokens_used >= unit.unit_token_budget)
            || (unit.unit_wall_budget_secs > 0
                && unit.epoch_wall_secs_used >= unit.unit_wall_budget_secs)
    }

    fn is_mission_budget_exceeded(mission: &MissionRecord) -> bool {
        (mission.mission_token_budget > 0 && mission.tokens_used >= mission.mission_token_budget)
            || (mission.mission_wall_budget_secs > 0
                && mission.wall_secs_used >= mission.mission_wall_budget_secs)
    }

    /// Atomically debits unit + mission budgets inside `BEGIN IMMEDIATE` and enforces Tier 1 & Tier 2 caps.
    pub fn debit_budget(
        &self,
        unit_id: &str,
        delta_tokens: u64,
        delta_active_wall_secs: u64,
    ) -> DaemonResult<BudgetDebitOutcome> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            let ts = now_ms();
            let ts_i64 = i64::try_from(ts).unwrap_or(i64::MAX);
            let d_tok = i64::try_from(delta_tokens).unwrap_or(i64::MAX);
            let d_wall = i64::try_from(delta_active_wall_secs).unwrap_or(i64::MAX);

            tx.execute(
                "UPDATE mission_units
                 SET tokens_used = tokens_used + ?2,
                     wall_secs_used = wall_secs_used + ?3,
                     epoch_tokens_used = epoch_tokens_used + ?2,
                     epoch_wall_secs_used = epoch_wall_secs_used + ?3,
                     updated_at_ms = ?4
                 WHERE unit_id = ?1",
                params![unit_id, d_tok, d_wall, ts_i64],
            )
            .map_err(sql_err)?;

            tx.execute(
                "UPDATE missions
                 SET tokens_used = tokens_used + ?2,
                     wall_secs_used = wall_secs_used + ?3,
                     updated_at_ms = ?4
                 WHERE mission_id = ?1",
                params![existing.mission_id, d_tok, d_wall, ts_i64],
            )
            .map_err(sql_err)?;

            let mut unit = Self::fetch_unit_tx(tx, unit_id)?
                .ok_or_else(|| DaemonError::Backend("unit missing after debit".to_owned()))?;
            let mut mission = Self::fetch_mission_tx(tx, &existing.mission_id)?
                .ok_or_else(|| DaemonError::Backend("mission missing after debit".to_owned()))?;

            let unit_exceeded = Self::is_unit_budget_exceeded(&unit);
            if unit_exceeded
                && matches!(
                    unit.status,
                    UnitStatus::Queued | UnitStatus::Running | UnitStatus::Paused
                )
            {
                tx.execute(
                    "UPDATE mission_units SET status = 'budget_exhausted', updated_at_ms = ?2 WHERE unit_id = ?1",
                    params![unit_id, ts_i64],
                )
                .map_err(sql_err)?;
                Self::append_event_tx(
                    tx,
                    &existing.mission_id,
                    Some(unit_id),
                    "budget_exceeded",
                    &json!({
                        "tier": "unit",
                        "epoch": unit.epoch,
                        "epoch_tokens_used": unit.epoch_tokens_used,
                        "tokens_used": unit.tokens_used,
                        "unit_token_budget": unit.unit_token_budget,
                        "epoch_wall_secs_used": unit.epoch_wall_secs_used,
                        "wall_secs_used": unit.wall_secs_used,
                        "unit_wall_budget_secs": unit.unit_wall_budget_secs,
                    }),
                    ts,
                )?;
                unit.status = UnitStatus::BudgetExhausted;
            }

            let mission_exceeded = Self::is_mission_budget_exceeded(&mission);
            if mission_exceeded && matches!(mission.status, MissionStatus::Pending | MissionStatus::Running) {
                tx.execute(
                    "UPDATE missions SET status = 'paused', updated_at_ms = ?2 WHERE mission_id = ?1",
                    params![existing.mission_id, ts_i64],
                )
                .map_err(sql_err)?;
                Self::append_event_tx(
                    tx,
                    &existing.mission_id,
                    Some(unit_id),
                    "budget_exceeded",
                    &json!({
                        "tier": "mission",
                        "tokens_used": mission.tokens_used,
                        "mission_token_budget": mission.mission_token_budget,
                        "wall_secs_used": mission.wall_secs_used,
                        "mission_wall_budget_secs": mission.mission_wall_budget_secs,
                    }),
                    ts,
                )?;
                mission.status = MissionStatus::Paused;
            }

            Ok(BudgetDebitOutcome {
                unit_exceeded,
                mission_exceeded,
                unit_status: unit.status,
                mission_status: mission.status,
                mission_tokens_used: mission.tokens_used,
                mission_wall_secs_used: mission.wall_secs_used,
            })
        })
    }

    /// Extends Tier 2 Mission budgets and optionally transitions `Paused -> Running`.
    pub fn extend_budget(
        &self,
        mission_id: &str,
        additional_tokens: u64,
        additional_wall_secs: u64,
        resume_if_paused: bool,
    ) -> DaemonResult<MissionRecord> {
        self.with_immediate_tx(|tx| {
            let mission = Self::fetch_mission_tx(tx, mission_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission '{mission_id}' not found"))
            })?;
            let ts = now_ms();
            let ts_i64 = i64::try_from(ts).unwrap_or(i64::MAX);
            let add_tok = i64::try_from(additional_tokens).unwrap_or(i64::MAX);
            let add_wall = i64::try_from(additional_wall_secs).unwrap_or(i64::MAX);

            let new_status = if resume_if_paused && mission.status == MissionStatus::Paused {
                MissionStatus::Running
            } else {
                mission.status
            };

            tx.execute(
                "UPDATE missions
                 SET mission_token_budget = CASE WHEN mission_token_budget > 0 THEN mission_token_budget + ?2 ELSE ?2 END,
                     mission_wall_budget_secs = CASE WHEN mission_wall_budget_secs > 0 THEN mission_wall_budget_secs + ?3 ELSE ?3 END,
                     status = ?4,
                     updated_at_ms = ?5
                 WHERE mission_id = ?1",
                params![
                    mission_id,
                    add_tok,
                    add_wall,
                    mission_status_to_str(new_status),
                    ts_i64,
                ],
            )
            .map_err(sql_err)?;

            Self::append_event_tx(
                tx,
                mission_id,
                None,
                "resumed",
                &json!({
                    "action": "extend_budget",
                    "additional_tokens": additional_tokens,
                    "additional_wall_secs": additional_wall_secs,
                    "new_status": mission_status_to_str(new_status),
                }),
                ts,
            )?;

            Self::fetch_mission_tx(tx, mission_id)?
                .ok_or_else(|| DaemonError::Backend("extended mission missing".to_owned()))
        })
    }

    /// Records a steering directive: returns `true` if the unit is live (`Running` or hot-`Paused`),
    /// or `false` if persisted into `pending_steer` for `Queued | Suspended` application.
    pub fn steer_unit(&self, unit_id: &str, message: &str) -> DaemonResult<(MissionUnitRecord, bool)> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            let ts = now_ms();
            let ts_i64 = i64::try_from(ts).unwrap_or(i64::MAX);
            let hot_live = matches!(existing.status, UnitStatus::Running)
                || (existing.status == UnitStatus::Paused && !existing.release_lock_on_pause);

            if !hot_live {
                let merged = match existing.pending_steer.as_deref() {
                    Some(prev) if !prev.trim().is_empty() => format!("{prev}\n{message}"),
                    _ => message.to_owned(),
                };
                tx.execute(
                    "UPDATE mission_units SET pending_steer = ?2, updated_at_ms = ?3 WHERE unit_id = ?1",
                    params![unit_id, merged, ts_i64],
                )
                .map_err(sql_err)?;
            }

            Self::append_event_tx(
                tx,
                &existing.mission_id,
                Some(unit_id),
                "steered",
                &json!({
                    "forwarded_hot": hot_live,
                    "message_len": message.len(),
                }),
                ts,
            )?;

            let updated = Self::fetch_unit_tx(tx, unit_id)?
                .ok_or_else(|| DaemonError::Backend("steered unit missing".to_owned()))?;
            Ok((updated, hot_live))
        })
    }

    /// Atomically pops any buffered `pending_steer` text when launching/resuming a unit.
    pub fn consume_pending_steer(&self, unit_id: &str) -> DaemonResult<Option<String>> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            if existing.pending_steer.is_some() {
                tx.execute(
                    "UPDATE mission_units SET pending_steer = NULL, updated_at_ms = ?2 WHERE unit_id = ?1",
                    params![unit_id, i64::try_from(now_ms()).unwrap_or(i64::MAX)],
                )
                .map_err(sql_err)?;
            }
            Ok(existing.pending_steer)
        })
    }

    /// Increments verified/candidate finding counters on a unit inside `BEGIN IMMEDIATE`.
    pub fn record_findings(
        &self,
        unit_id: &str,
        verified_delta: usize,
        candidate_delta: usize,
    ) -> DaemonResult<MissionUnitRecord> {
        self.with_immediate_tx(|tx| {
            let _existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            let ts = now_ms();
            tx.execute(
                "UPDATE mission_units
                 SET verified_findings = verified_findings + ?2,
                     candidate_findings = candidate_findings + ?3,
                     updated_at_ms = ?4
                 WHERE unit_id = ?1",
                params![
                    unit_id,
                    i64::try_from(verified_delta).unwrap_or(0),
                    i64::try_from(candidate_delta).unwrap_or(0),
                    i64::try_from(ts).unwrap_or(i64::MAX),
                ],
            )
            .map_err(sql_err)?;
            Self::fetch_unit_tx(tx, unit_id)?
                .ok_or_else(|| DaemonError::Backend("unit missing after findings update".to_owned()))
        })
    }

    /// Advances a unit to Clean-Epoch `E#(epoch+1)` with a fresh `session_dir` and `events_log_path`.
    pub fn advance_clean_epoch(
        &self,
        unit_id: &str,
        new_prompt: &str,
        new_session_id: &str,
        new_session_dir: &str,
        new_events_log_path: &str,
        new_radix_state_path: Option<&str>,
    ) -> DaemonResult<MissionUnitRecord> {
        self.with_immediate_tx(|tx| {
            let existing = Self::fetch_unit_tx(tx, unit_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission unit '{unit_id}' not found"))
            })?;
            let ts = now_ms();
            let next_epoch = existing.epoch.saturating_add(1);
            tx.execute(
                "UPDATE mission_units
                 SET epoch = ?2,
                     prompt = ?3,
                     status = 'queued',
                     session_id = ?4,
                     session_dir = ?5,
                     events_log_path = ?6,
                     head_event_id = NULL,
                     radix_state_path = ?7,
                     epoch_tokens_used = 0,
                     epoch_wall_secs_used = 0,
                     release_lock_on_pause = 0,
                     updated_at_ms = ?8
                 WHERE unit_id = ?1",
                params![
                    unit_id,
                    i64::from(next_epoch),
                    new_prompt,
                    new_session_id,
                    new_session_dir,
                    new_events_log_path,
                    new_radix_state_path,
                    i64::try_from(ts).unwrap_or(i64::MAX),
                ],
            )
            .map_err(sql_err)?;

            Self::append_event_tx(
                tx,
                &existing.mission_id,
                Some(unit_id),
                "clean_epoch",
                &json!({
                    "from_epoch": existing.epoch,
                    "to_epoch": next_epoch,
                    "new_session_dir": new_session_dir,
                }),
                ts,
            )?;

            Self::fetch_unit_tx(tx, unit_id)?
                .ok_or_else(|| DaemonError::Backend("unit missing after clean_epoch".to_owned()))
        })
    }

    /// Reconciles `missions.status` once no units remain `Queued | Running | Paused | Suspended`.
    pub fn reconcile_mission_completion(&self, mission_id: &str) -> DaemonResult<MissionRecord> {
        self.with_immediate_tx(|tx| {
            let mission = Self::fetch_mission_tx(tx, mission_id)?.ok_or_else(|| {
                DaemonError::InvalidTarget(format!("mission '{mission_id}' not found"))
            })?;
            if !matches!(mission.status, MissionStatus::Running | MissionStatus::Pending) {
                return Ok(mission);
            }
            let units = Self::list_units_conn(tx, mission_id)?;
            if units.is_empty() {
                return Ok(mission);
            }
            let has_active_or_pending = units.iter().any(|u| {
                matches!(
                    u.status,
                    UnitStatus::Queued | UnitStatus::Running | UnitStatus::Paused | UnitStatus::Suspended
                )
            });
            if has_active_or_pending {
                return Ok(mission);
            }

            let has_budget_exhausted = units.iter().any(|u| u.status == UnitStatus::BudgetExhausted);
            let all_cancelled = units.iter().all(|u| u.status == UnitStatus::Cancelled);
            let all_failed_or_cancelled = units.iter().all(|u| {
                matches!(u.status, UnitStatus::Failed | UnitStatus::Cancelled)
            });
            let next_status = if has_budget_exhausted {
                MissionStatus::Paused
            } else if all_cancelled {
                MissionStatus::Cancelled
            } else if all_failed_or_cancelled
                && units.iter().any(|u| u.status == UnitStatus::Failed)
            {
                MissionStatus::Failed
            } else {
                MissionStatus::Completed
            };
            let ts = now_ms();
            tx.execute(
                "UPDATE missions SET status = ?2, updated_at_ms = ?3 WHERE mission_id = ?1",
                params![
                    mission_id,
                    mission_status_to_str(next_status),
                    i64::try_from(ts).unwrap_or(i64::MAX),
                ],
            )
            .map_err(sql_err)?;
            Self::append_event_tx(
                tx,
                mission_id,
                None,
                if next_status == MissionStatus::Failed { "failed" } else { "completed" },
                &json!({ "status": mission_status_to_str(next_status) }),
                ts,
            )?;
            Self::fetch_mission_tx(tx, mission_id)?
                .ok_or_else(|| DaemonError::Backend("mission missing after reconcile".to_owned()))
        })
    }

    pub fn get_mission(&self, mission_id: &str) -> DaemonResult<Option<MissionRecord>> {
        self.with_conn(|conn| Self::fetch_mission_tx(conn, mission_id))
    }

    pub fn get_unit(&self, unit_id: &str) -> DaemonResult<Option<MissionUnitRecord>> {
        self.with_conn(|conn| Self::fetch_unit_tx(conn, unit_id))
    }

    pub fn list_missions(&self) -> DaemonResult<Vec<MissionRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT mission_id, title, status, scenario_profile, workdir, max_slots,
                            mission_token_budget, mission_wall_budget_secs, tokens_used, wall_secs_used,
                            advisor_session_id, provenance, source_cloud_task_id, created_at_ms, updated_at_ms
                     FROM missions ORDER BY created_at_ms DESC",
                )
                .map_err(sql_err)?;
            let rows = stmt.query_map([], Self::read_mission_row).map_err(sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sql_err)?);
            }
            Ok(out)
        })
    }

    pub fn list_units(&self, mission_id: &str) -> DaemonResult<Vec<MissionUnitRecord>> {
        self.with_conn(|conn| Self::list_units_conn(conn, mission_id))
    }

    pub fn list_events(&self, mission_id: &str, limit: usize) -> DaemonResult<Vec<MissionEventRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, mission_id, unit_id, event_kind, payload_json, created_at_ms
                     FROM mission_events WHERE mission_id = ?1
                     ORDER BY seq DESC LIMIT ?2",
                )
                .map_err(sql_err)?;
            let rows = stmt
                .query_map(params![mission_id, i64::try_from(limit.max(1)).unwrap_or(100)], |row| {
                    let raw_payload: String = row.get(4)?;
                    let payload_json = serde_json::from_str(&raw_payload).unwrap_or(Value::Null);
                    Ok(MissionEventRecord {
                        seq: row.get(0)?,
                        mission_id: row.get(1)?,
                        unit_id: row.get(2)?,
                        event_kind: row.get(3)?,
                        payload_json,
                        created_at_ms: u64::try_from(row.get::<_, i64>(5)?.max(0)).unwrap_or(0),
                    })
                })
                .map_err(sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(sql_err)?);
            }
            out.reverse();
            Ok(out)
        })
    }

    /// Builds an authoritative [`MissionSummarySnapshot`] for `mission_id` (or latest active mission).
    pub fn snapshot(
        &self,
        mission_id: Option<&str>,
        cloud_tasks: Vec<CloudWorkerTaskSummary>,
    ) -> DaemonResult<Option<MissionSummarySnapshot>> {
        self.with_conn(|conn| {
            let mission = match mission_id {
                Some(id) => Self::fetch_mission_tx(conn, id)?,
                None => conn
                    .query_row(
                        "SELECT mission_id, title, status, scenario_profile, workdir, max_slots,
                                mission_token_budget, mission_wall_budget_secs, tokens_used, wall_secs_used,
                                advisor_session_id, provenance, source_cloud_task_id, created_at_ms, updated_at_ms
                         FROM missions
                         ORDER BY CASE status WHEN 'running' THEN 0 WHEN 'paused' THEN 1 WHEN 'pending' THEN 2 ELSE 3 END,
                                  updated_at_ms DESC
                         LIMIT 1",
                        [],
                        Self::read_mission_row,
                    )
                    .optional()
                    .map_err(sql_err)?,
            };

            let Some(mission) = mission else {
                if cloud_tasks.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(MissionSummarySnapshot {
                    mission_id: None,
                    title: String::new(),
                    status: None,
                    active_slots: 0,
                    max_slots: 0,
                    queued_count: 0,
                    stalled_count: 0,
                    completed_count: 0,
                    total_tokens_used: 0,
                    mission_token_budget: 0,
                    wall_secs_used: 0,
                    mission_wall_budget_secs: 0,
                    units: Vec::new(),
                    cloud_tasks,
                    updated_at_ms: now_ms(),
                }));
            };

            let units = Self::list_units_conn(conn, &mission.mission_id)?;
            let active_slots = units.iter().filter(|u| u.status == UnitStatus::Running).count();
            let queued_count = units.iter().filter(|u| u.status == UnitStatus::Queued).count();
            let stalled_count = units
                .iter()
                .filter(|u| {
                    matches!(
                        u.status,
                        UnitStatus::Paused | UnitStatus::Suspended | UnitStatus::BudgetExhausted
                    )
                })
                .count();
            let completed_count = units
                .iter()
                .filter(|u| {
                    matches!(
                        u.status,
                        UnitStatus::Succeeded | UnitStatus::Failed | UnitStatus::Cancelled
                    )
                })
                .count();

            Ok(Some(MissionSummarySnapshot {
                mission_id: Some(mission.mission_id),
                title: mission.title,
                status: Some(mission.status),
                active_slots,
                max_slots: mission.max_slots,
                queued_count,
                stalled_count,
                completed_count,
                total_tokens_used: mission.tokens_used,
                mission_token_budget: mission.mission_token_budget,
                wall_secs_used: mission.wall_secs_used,
                mission_wall_budget_secs: mission.mission_wall_budget_secs,
                units: units.iter().map(MissionUnitRecord::to_summary).collect(),
                cloud_tasks,
                updated_at_ms: mission.updated_at_ms,
            }))
        })
    }
}
