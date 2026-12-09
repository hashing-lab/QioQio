//! Persistence for task lists, milestones and schedules.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::params;

use crate::domain::{
    MilestoneSource, MilestoneStatus, ScheduledTask, TaskSource, TaskStepStatus, ThreadId,
    ThreadMilestone, ThreadTaskItem,
};

use super::DesktopDb;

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

    pub fn replace_scheduled_tasks(&self, tasks: &[ScheduledTask]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM scheduled_tasks", [])?;
        for task in tasks {
            tx.execute(
                "INSERT INTO scheduled_tasks (id, project_id, thread_id, payload_json, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    task.id,
                    task.project_id,
                    task.thread_id,
                    serde_json::to_string(task)?,
                    task.updated_at_ms,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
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
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM scheduled_tasks WHERE id = ?1", params![id])?;
        Ok(())
    }
}
