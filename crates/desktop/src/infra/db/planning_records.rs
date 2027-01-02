//! Persistence for task lists, milestones and schedules.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::params;

use crate::domain::{
    MilestoneSource, MilestoneStatus, ScheduledTask, TaskSource, TaskStepStatus, ThreadId,
    ThreadMilestone, ThreadTaskItem,
};

use super::DesktopDb;

/// Raw `thread_tasks` row preserved across `DesktopDb::seed_snapshot` table rebuilds.
pub(super) struct ThreadTaskRow {
    pub id: String,
    pub thread_id: String,
    pub position: i64,
    pub title: String,
    pub status_json: String,
    pub source_json: String,
    pub detail: Option<String>,
    pub updated_at_ms: i64,
}

/// Raw `thread_milestones` row preserved across `DesktopDb::seed_snapshot` table rebuilds.
pub(super) struct ThreadMilestoneRow {
    pub id: String,
    pub thread_id: String,
    pub position: i64,
    pub title: String,
    pub status_json: String,
    pub source_json: String,
    pub checkpoint_git_ref: Option<String>,
    pub reached_at_ms: Option<i64>,
}

pub(super) fn read_all_thread_task_rows(conn: &rusqlite::Connection) -> Result<Vec<ThreadTaskRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, position, title, status_json, source_json, detail, updated_at_ms
         FROM thread_tasks ORDER BY thread_id, position ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(ThreadTaskRow {
            id: row.get(0)?,
            thread_id: row.get(1)?,
            position: row.get(2)?,
            title: row.get(3)?,
            status_json: row.get(4)?,
            source_json: row.get(5)?,
            detail: row.get(6)?,
            updated_at_ms: row.get(7)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub(super) fn insert_thread_task_row(conn: &rusqlite::Connection, row: &ThreadTaskRow) -> Result<()> {
    conn.execute(
        "INSERT INTO thread_tasks (id, thread_id, position, title, status_json, source_json, detail, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            row.id,
            row.thread_id,
            row.position,
            row.title,
            row.status_json,
            row.source_json,
            row.detail,
            row.updated_at_ms,
        ],
    )?;
    Ok(())
}

pub(super) fn read_all_thread_milestone_rows(
    conn: &rusqlite::Connection,
) -> Result<Vec<ThreadMilestoneRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, position, title, status_json, source_json, checkpoint_git_ref, reached_at_ms
         FROM thread_milestones ORDER BY thread_id, position ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(ThreadMilestoneRow {
            id: row.get(0)?,
            thread_id: row.get(1)?,
            position: row.get(2)?,
            title: row.get(3)?,
            status_json: row.get(4)?,
            source_json: row.get(5)?,
            checkpoint_git_ref: row.get(6)?,
            reached_at_ms: row.get(7)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub(super) fn insert_thread_milestone_row(
    conn: &rusqlite::Connection,
    row: &ThreadMilestoneRow,
) -> Result<()> {
    conn.execute(
        "INSERT INTO thread_milestones (id, thread_id, position, title, status_json, source_json, checkpoint_git_ref, reached_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            row.id,
            row.thread_id,
            row.position,
            row.title,
            row.status_json,
            row.source_json,
            row.checkpoint_git_ref,
            row.reached_at_ms,
        ],
    )?;
    Ok(())
}

impl DesktopDb {
    pub fn load_all_thread_tasks(&self) -> Result<HashMap<ThreadId, Vec<ThreadTaskItem>>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, thread_id, title, status_json, source_json, detail, updated_at_ms
             FROM thread_tasks ORDER BY thread_id, position ASC",
        )?;
        let mut out: HashMap<ThreadId, Vec<ThreadTaskItem>> = HashMap::new();
        let rows = stmt.query_map([], |row| {
            let status_raw: String = row.get(3)?;
            let source_raw: String = row.get(4)?;
            let status: TaskStepStatus =
                serde_json::from_str(&status_raw).unwrap_or(TaskStepStatus::Pending);
            let source: TaskSource =
                serde_json::from_str(&source_raw).unwrap_or(TaskSource::User);
            Ok(ThreadTaskItem {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                title: row.get(2)?,
                status,
                source,
                detail: row.get(5)?,
                updated_at_ms: row.get(6)?,
            })
        })?;
        for item in rows {
            let item = item?;
            out.entry(item.thread_id.clone()).or_default().push(item);
        }
        Ok(out)
    }

    pub fn replace_thread_tasks(&self, thread_id: &str, items: &[ThreadTaskItem]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM thread_tasks WHERE thread_id = ?1",
            params![thread_id],
        )?;
        for (idx, item) in items.iter().enumerate() {
            tx.execute(
                "INSERT INTO thread_tasks (id, thread_id, position, title, status_json, source_json, detail, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    item.id,
                    thread_id,
                    idx as i64,
                    item.title,
                    serde_json::to_string(&item.status)?,
                    serde_json::to_string(&item.source)?,
                    item.detail,
                    item.updated_at_ms,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_all_thread_milestones(&self) -> Result<HashMap<ThreadId, Vec<ThreadMilestone>>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, thread_id, title, status_json, source_json, checkpoint_git_ref, reached_at_ms
             FROM thread_milestones ORDER BY thread_id, position ASC",
        )?;
        let mut out: HashMap<ThreadId, Vec<ThreadMilestone>> = HashMap::new();
        let rows = stmt.query_map([], |row| {
            let status_raw: String = row.get(3)?;
            let source_raw: String = row.get(4)?;
            let status: MilestoneStatus =
                serde_json::from_str(&status_raw).unwrap_or(MilestoneStatus::Planned);
            let source: MilestoneSource =
                serde_json::from_str(&source_raw).unwrap_or(MilestoneSource::User);
            Ok(ThreadMilestone {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                title: row.get(2)?,
                status,
                source,
                checkpoint_git_ref: row.get(5)?,
                reached_at_ms: row.get(6)?,
            })
        })?;
        for item in rows {
            let item = item?;
            out.entry(item.thread_id.clone()).or_default().push(item);
        }
        Ok(out)
    }

    pub fn replace_thread_milestones(
        &self,
        thread_id: &str,
        items: &[ThreadMilestone],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM thread_milestones WHERE thread_id = ?1",
            params![thread_id],
        )?;
        for (idx, item) in items.iter().enumerate() {
            tx.execute(
                "INSERT INTO thread_milestones (id, thread_id, position, title, status_json, source_json, checkpoint_git_ref, reached_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    item.id,
                    thread_id,
                    idx as i64,
                    item.title,
                    serde_json::to_string(&item.status)?,
                    serde_json::to_string(&item.source)?,
                    item.checkpoint_git_ref,
                    item.reached_at_ms,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_scheduled_tasks(&self) -> Result<Vec<ScheduledTask>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT payload_json FROM scheduled_tasks ORDER BY updated_at_ms DESC",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for raw in rows {
            let raw = raw?;
            if let Ok(task) = serde_json::from_str::<ScheduledTask>(&raw) {
                out.push(task);
            }
        }
        Ok(out)
    }

    pub fn upsert_scheduled_task(&self, task: &ScheduledTask) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO scheduled_tasks (id, project_id, thread_id, payload_json, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
                project_id = excluded.project_id,
                thread_id = excluded.thread_id,
                payload_json = excluded.payload_json,
                updated_at_ms = excluded.updated_at_ms",
            params![
                task.id,
                task.project_id,
                task.thread_id,
                serde_json::to_string(task)?,
                task.updated_at_ms,
            ],
        )?;
        Ok(())
    }

    pub fn delete_scheduled_task(&self, id: &str) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM scheduled_tasks WHERE id = ?1", params![id])?;
        tx.execute(
            "DELETE FROM desktop_schedule_owners WHERE schedule_id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn save_daemon_schedule_cache(
        &self, endpoint: &str, task: &ScheduledTask, pending: bool,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO desktop_schedule_owners(schedule_id, endpoint, pending) VALUES (?1, ?2, ?3)
             ON CONFLICT(schedule_id) DO UPDATE SET endpoint=excluded.endpoint, pending=excluded.pending",
            params![task.id, endpoint, pending],
        )?;
        tx.execute(
            "INSERT INTO scheduled_tasks(id, project_id, thread_id, payload_json, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET project_id=excluded.project_id, thread_id=excluded.thread_id, payload_json=excluded.payload_json, updated_at_ms=excluded.updated_at_ms",
            params![task.id, task.project_id, task.thread_id, serde_json::to_string(task)?, task.updated_at_ms],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn load_owned_schedules(&self, endpoint: Option<&str>, pending: bool) -> Result<Vec<ScheduledTask>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT t.payload_json FROM scheduled_tasks t
             LEFT JOIN desktop_schedule_owners o ON t.id=o.schedule_id
             WHERE (?1 IS NULL AND o.schedule_id IS NULL) OR
               (o.endpoint=?1 AND (?2=0 OR o.pending=1))
             ORDER BY t.updated_at_ms DESC"
        )?;
        let payloads = stmt.query_map(params![endpoint, pending], |row| row.get::<_, String>(0))?;
        let mut tasks = Vec::new();
        for payload in payloads {
            tasks.push(serde_json::from_str(&payload?)?);
        }
        Ok(tasks)
    }

    pub(crate) fn prune_daemon_schedule_cache(&self, endpoint: &str, live: &[ScheduledTask]) -> Result<()> {
        let live_ids: std::collections::HashSet<&str> = live.iter().map(|t| t.id.as_str()).collect();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let cached: Vec<String> = {
            let mut stmt = tx.prepare("SELECT schedule_id FROM desktop_schedule_owners WHERE endpoint=?1 AND pending=0")?;
            stmt.query_map(params![endpoint], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        for id in cached.iter().filter(|id| !live_ids.contains(id.as_str())) {
            tx.execute("DELETE FROM scheduled_tasks WHERE id=?1", params![id])?;
            tx.execute("DELETE FROM desktop_schedule_owners WHERE schedule_id=?1", params![id])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn load_local_schedule_runs(&self) -> Result<Vec<qioqio_contract::ScheduleRunRecord>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare("SELECT payload_json FROM local_schedule_runs ORDER BY started_at_ms DESC LIMIT 100")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut records = Vec::new();
        for row in rows {
            records.push(serde_json::from_str(&row?)?);
        }
        Ok(records)
    }

    /// Compare the durable state under a SQLite write lock before changing a local claim.
    pub(crate) fn update_local_schedule_states(
        &self,
        changes: &[(&ScheduledTask, &ScheduledTask)],
        origin: Option<qioqio_contract::ScheduleRunOrigin>,
    ) -> Result<()> {
        use rusqlite::{OptionalExtension as _, TransactionBehavior};
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (prior, next) in changes {
            let payload: Option<String> = tx.query_row(
                "SELECT payload_json FROM scheduled_tasks WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM desktop_schedule_owners WHERE schedule_id=?1)",
                params![prior.id], |row| row.get(0),
            ).optional()?;
            let current = payload.as_deref().map(serde_json::from_str::<ScheduledTask>).transpose()?;
            anyhow::ensure!(current.as_ref() == Some(*prior), "schedule changed in another client");
            tx.execute(
                "UPDATE scheduled_tasks SET payload_json = ?1, updated_at_ms = ?2 WHERE id = ?3",
                params![serde_json::to_string(next)?, next.updated_at_ms, prior.id],
            )?;
            let run = next.active_run_id.as_deref().or(prior.active_run_id.as_deref());
            if let Some(run) = run.filter(|id| id.starts_with("local-run-")) {
                let finished = next.active_run_id.is_none().then_some(next.updated_at_ms);
                let started = next.last_run_at_ms.or(prior.last_run_at_ms).unwrap_or(next.updated_at_ms);
                let previous: Option<String> = tx.query_row(
                    "SELECT payload_json FROM local_schedule_runs WHERE run_id=?1",
                    params![run], |row| row.get(0),
                ).optional()?;
                let trigger_origin = match previous {
                    Some(payload) => serde_json::from_str::<qioqio_contract::ScheduleRunRecord>(&payload)?.trigger_origin,
                    None if prior.active_run_id.is_none() && next.active_run_id.as_deref() == Some(run) => origin,
                    None => None,
                };
                let record = qioqio_contract::ScheduleRunRecord {
                    id: run.to_owned(), schedule_id: next.id.clone(), started_at_ms: started,
                    finished_at_ms: finished, status: next.last_status, executor: "desktop".to_owned(),
                    trigger_origin, summary: None, error: next.last_error.clone(),
                };
                tx.execute(
                    "INSERT INTO local_schedule_runs(run_id, started_at_ms, payload_json) VALUES (?1, ?2, ?3)
                     ON CONFLICT(run_id) DO UPDATE SET payload_json=excluded.payload_json",
                    params![run, started, serde_json::to_string(&record)?],
                )?;
            } else if prior.active_run_id.is_none()
                && next.active_run_id.is_none()
                && next.last_status == qioqio_contract::ScheduleRunStatus::Missed
                && let Some(due) = prior.next_run_at_ms
                && next.next_run_at_ms != Some(due)
            {
                let record = qioqio_contract::ScheduleRunRecord {
                    id: format!("local-missed-{}-{due}", next.id), schedule_id: next.id.clone(),
                    started_at_ms: due, finished_at_ms: Some(next.updated_at_ms),
                    status: qioqio_contract::ScheduleRunStatus::Missed, executor: "desktop".to_owned(),
                    trigger_origin: Some(qioqio_contract::ScheduleRunOrigin::Timer),
                    summary: None, error: None,
                };
                tx.execute(
                    "INSERT OR IGNORE INTO local_schedule_runs(run_id, started_at_ms, payload_json) VALUES (?1, ?2, ?3)",
                    params![record.id, due, serde_json::to_string(&record)?],
                )?;
            }
        }
        tx.execute(
            "DELETE FROM local_schedule_runs WHERE run_id NOT IN
             (SELECT run_id FROM local_schedule_runs ORDER BY started_at_ms DESC LIMIT 100)", [],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn save_schedule_receipt(
        &self,
        endpoint: &str,
        id: &str,
        run: &str,
        receipt: &qioqio_contract::ReportScheduleRunRequest,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT OR IGNORE INTO schedule_receipt_outbox (endpoint, schedule_id, run_id, receipt_json) VALUES (?1, ?2, ?3, ?4)",
            params![endpoint, id, run, serde_json::to_string(receipt)?],
        )?;
        Ok(())
    }

    pub(crate) fn load_schedule_receipts(
        &self,
        endpoint: &str,
    ) -> Result<Vec<(String, String, qioqio_contract::ReportScheduleRunRequest)>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT schedule_id, run_id, receipt_json FROM schedule_receipt_outbox WHERE endpoint = ?1",
        )?;
        let mut rows = stmt.query(params![endpoint])?;
        let mut receipts = Vec::new();
        while let Some(row) = rows.next()? {
            let payload: String = row.get(2)?;
            receipts.push((row.get(0)?, row.get(1)?, serde_json::from_str(&payload)?));
        }
        Ok(receipts)
    }

    pub(crate) fn remove_schedule_receipt(&self, endpoint: &str, id: &str, run: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM schedule_receipt_outbox WHERE endpoint = ?1 AND schedule_id = ?2 AND run_id = ?3",
            params![endpoint, id, run],
        )?;
        Ok(())
    }

    pub(crate) fn save_schedule_review_link(
        &self, run_id: &str, link: &crate::state::app_state::ScheduleReviewLink,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT OR IGNORE INTO schedule_review_links(run_id,payload_json,created_at_ms)
             SELECT ?1,?2,?3 WHERE EXISTS (SELECT 1 FROM local_schedule_runs WHERE run_id=?1)",
            params![run_id, serde_json::to_string(link)?, chrono::Utc::now().timestamp_millis()],
        )?;
        conn.execute("DELETE FROM schedule_review_links WHERE run_id NOT IN (SELECT run_id FROM local_schedule_runs)", [])?;
        Ok(())
    }

    pub(crate) fn load_schedule_review_links(&self)
        -> Result<std::collections::HashMap<String, crate::state::app_state::ScheduleReviewLink>>
    {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare("SELECT links.run_id,links.payload_json FROM schedule_review_links links
            INNER JOIN local_schedule_runs runs ON runs.run_id=links.run_id LIMIT 100")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        rows.map(|row| {
            let (id, payload) = row?;
            Ok((id, serde_json::from_str(&payload)?))
        }).collect()
    }
}

#[cfg(test)]
mod schedule_durability_tests {
    use super::*;
    use qioqio_contract::{ReportScheduleRunRequest, ScheduleRunStatus};

    fn schedule() -> ScheduledTask {
        serde_json::from_value(serde_json::json!({
            "id": "one", "title": "Review notes", "prompt": "Summarize notes",
            "trigger": { "kind": "interval", "everySecs": 300 }
        })).unwrap()
    }

    #[test]
    fn schedule_local_claim_rejects_a_second_client_and_storage_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        let a = DesktopDb::open_file(&path).unwrap();
        let b = DesktopDb::open_file(&path).unwrap();
        let task = schedule();
        a.upsert_scheduled_task(&task).unwrap();
        let mut first = task.clone();
        first.active_run_id = Some("local-run-first".into());
        first.last_status = ScheduleRunStatus::Running;
        a.update_local_schedule_states(&[(&task, &first)], Some(qioqio_contract::ScheduleRunOrigin::Manual)).unwrap();
        let mut second = task.clone();
        second.active_run_id = Some("local-run-second".into());
        assert!(b.update_local_schedule_states(&[(&task, &second)], Some(qioqio_contract::ScheduleRunOrigin::Manual)).is_err());
        assert_eq!(b.load_scheduled_tasks().unwrap(), vec![first.clone()]);
        let reopened = DesktopDb::open_file(&path).unwrap();
        let runs = reopened.load_local_schedule_runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "local-run-first");
        assert_eq!(runs[0].status, ScheduleRunStatus::Running);
        assert_eq!(runs[0].trigger_origin, Some(qioqio_contract::ScheduleRunOrigin::Manual));
        let link = crate::state::app_state::ScheduleReviewLink {
            schedule_id: task.id.clone(), thread_id: "fixture-thread".into(), turn_id: "fixture-turn".into(),
            checkpoint: Some(("cp-one".into(), 1)), workspace_root: None, artifacts: Vec::new(),
        };
        a.save_schedule_review_link("fixture-missing-run", &link).unwrap();
        a.save_schedule_review_link("local-run-first", &link).unwrap();
        let links = DesktopDb::open_file(&path).unwrap().load_schedule_review_links().unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links["local-run-first"].turn_id, "fixture-turn");
        b.lock_conn().unwrap().execute_batch("PRAGMA query_only = ON").unwrap();
        assert!(b.update_local_schedule_states(&[(&first, &second)], Some(qioqio_contract::ScheduleRunOrigin::Manual)).is_err());
        assert_eq!(a.load_scheduled_tasks().unwrap(), vec![first]);
    }

    #[test]
    fn schedule_missed_local_occurrence_is_persisted_without_claiming() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        let db = DesktopDb::open_file(&path).unwrap();
        let mut task = schedule();
        task.next_run_at_ms = Some(1_000);
        db.upsert_scheduled_task(&task).unwrap();
        let mut skipped = task.clone();
        skipped.last_status = ScheduleRunStatus::Missed;
        skipped.updated_at_ms = 500_000;
        skipped.next_run_at_ms = Some(800_000);
        db.update_local_schedule_states(&[(&task, &skipped)], None).unwrap();
        db.update_local_schedule_states(&[(&skipped, &skipped)], None).unwrap();
        let db = DesktopDb::open_file(&path).unwrap();
        let runs = db.load_local_schedule_runs().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].started_at_ms, 1_000);
        assert_eq!(runs[0].status, ScheduleRunStatus::Missed);
        assert_eq!(runs[0].trigger_origin, Some(qioqio_contract::ScheduleRunOrigin::Timer));
        assert_eq!(db.load_scheduled_tasks().unwrap()[0].run_count, 0);
    }

    #[test]
    fn schedule_daemon_drafts_never_become_local_claims_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        let endpoint = "http://127.0.0.1:1";
        let original = schedule();
        let db = DesktopDb::open_file(&path).unwrap();
        db.save_daemon_schedule_cache(endpoint, &original, true).unwrap();
        drop(db);
        let db = DesktopDb::open_file(&path).unwrap();
        assert!(db.load_owned_schedules(None, false).unwrap().is_empty());
        assert_eq!(db.load_owned_schedules(Some(endpoint), true).unwrap(), vec![original.clone()]);
        assert!(db.update_local_schedule_states(&[(&original, &original)], Some(qioqio_contract::ScheduleRunOrigin::Manual)).is_err());
        db.save_daemon_schedule_cache(endpoint, &original, false).unwrap();
        assert!(db.load_owned_schedules(Some(endpoint), true).unwrap().is_empty());
    }

    #[test]
    fn schedule_receipt_outbox_survives_reopen_and_keeps_first_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        let endpoint = "http://127.0.0.1:1";
        let receipt = ReportScheduleRunRequest {
            status: ScheduleRunStatus::Succeeded,
            run_id: Some("run-1".into()),
            executor: Some("desktop".into()),
            summary: Some("Done".into()),
            error: None,
            finished_at_ms: Some(300),
        };
        let a = DesktopDb::open_file(&path).unwrap();
        a.save_schedule_receipt(endpoint, "s", "run-1", &receipt).unwrap();
        let mut duplicate = receipt.clone();
        duplicate.status = ScheduleRunStatus::Failed;
        a.save_schedule_receipt(endpoint, "s", "run-1", &duplicate).unwrap();
        drop(a);
        let b = DesktopDb::open_file(&path).unwrap();
        assert!(b.load_schedule_receipts("http://127.0.0.1:2").unwrap().is_empty());
        let pending = b.load_schedule_receipts(endpoint).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].2.status, ScheduleRunStatus::Succeeded);
        b.remove_schedule_receipt(endpoint, "s", "run-1").unwrap();
        assert!(b.load_schedule_receipts(endpoint).unwrap().is_empty());
    }
}
