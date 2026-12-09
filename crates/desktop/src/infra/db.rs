use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use rusqlite::{Connection, params};

use crate::domain::{
    DiffFile, MilestoneSource, MilestoneStatus, Project, ReasoningEffort, ScheduledTask,
    SessionStatus, TaskSource, TaskStepStatus, Thread, ThreadId, ThreadMilestone, ThreadTaskItem,
    TimelineItem, WorkMode, WorkspaceSnapshot, WorkspaceStrategy,
};
use crate::infra::service::AgentBackend;

const SCHEMA_VERSION: i32 = 11;
const MIGRATION_0001: &str = include_str!("../../migrations/0001_init.sql");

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

    fn configure_and_migrate(&self, enable_wal: bool) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        if enable_wal {
            let _: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))?;
        }
        let version: i32 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
        if version < 1 {
            conn.execute_batch(MIGRATION_0001)
                .context("failed applying 0001_init.sql migration")?;
            Self::record_audit(&conn, "MIGRATE", "Applied 0001_init.sql (schema v1)");
        }
        if version < SCHEMA_VERSION {
            let mut has_agent_col = false;
            let mut has_activity_col = false;
            let mut has_created_at_col = false;
            let mut has_pinned_at_col = false;
            let mut has_archived_col = false;
            let mut has_archived_at_col = false;
            let mut has_last_input_col = false;
            let mut has_last_turn_input_col = false;
            let mut has_active_est_col = false;
            let mut has_pending_compact_req_col = false;
            let mut has_thread_modules_col = false;
            let mut has_project_modules_col = false;
            {
                let mut stmt = conn.prepare("PRAGMA table_info(projects);")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let name: String = row.get(1)?;
                    if name == "module_overrides_json" {
                        has_project_modules_col = true;
                    }
                }
            }
            {
                let mut stmt = conn.prepare("PRAGMA table_info(threads);")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let name: String = row.get(1)?;
                    match name.as_str() {
                        "agent_backend_json" => has_agent_col = true,
                        "last_activity_ms" => has_activity_col = true,
                        "created_at_ms" => has_created_at_col = true,
                        "pinned_at_ms" => has_pinned_at_col = true,
                        "archived" => has_archived_col = true,
                        "archived_at_ms" => has_archived_at_col = true,
                        "last_input_tokens" => has_last_input_col = true,
                        "last_turn_input_tokens" => has_last_turn_input_col = true,
                        "active_context_tokens_est" => has_active_est_col = true,
                        "pending_compaction_request_id" => has_pending_compact_req_col = true,
                        "module_overrides_json" => has_thread_modules_col = true,
                        _ => {}
                    }
                }
            }
            if !has_project_modules_col {
                conn.execute_batch(
                    "ALTER TABLE projects ADD COLUMN module_overrides_json TEXT NOT NULL DEFAULT '{}';",
                )
                .context("failed adding module_overrides_json column to projects")?;
            }
            if !has_agent_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';",
                )
                .context("failed adding agent_backend_json column to threads")?;
            }
            if !has_activity_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;",
                )
                .context("failed adding last_activity_ms column to threads")?;
            }
            if !has_created_at_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN created_at_ms INTEGER NOT NULL DEFAULT 0;
                     UPDATE threads SET created_at_ms = last_activity_ms WHERE created_at_ms = 0 AND last_activity_ms > 0;",
                )
                .context("failed adding created_at_ms column to threads")?;
            }
            if !has_archived_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;",
                )
                .context("failed adding archived column to threads")?;
            }
            if !has_archived_at_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN archived_at_ms INTEGER NOT NULL DEFAULT 0;",
                )
                .context("failed adding archived_at_ms column to threads")?;
            }
            if !has_pinned_at_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;",
                )
                .context("failed adding pinned_at_ms column to threads")?;
            }
            if !has_last_input_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN last_input_tokens INTEGER;",
                )
                .context("failed adding last_input_tokens column to threads")?;
            }
            if !has_last_turn_input_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN last_turn_input_tokens INTEGER;",
                )
                .context("failed adding last_turn_input_tokens column to threads")?;
            }
            if !has_active_est_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN active_context_tokens_est INTEGER;",
                )
                .context("failed adding active_context_tokens_est column to threads")?;
            }
            if !has_pending_compact_req_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN pending_compaction_request_id TEXT;",
                )
                .context("failed adding pending_compaction_request_id column to threads")?;
            }
            if !has_thread_modules_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN module_overrides_json TEXT NOT NULL DEFAULT '{}';",
                )
                .context("failed adding module_overrides_json column to threads")?;
            }
            // Legacy v1..v5 threads persisted unverified placeholder `context_used_tokens` (e.g. 4_200)
            // and hardcoded `context_limit_tokens = 200_000`.
            // - Clear unverified usage/window placeholders when no runtime telemetry exists.
            // - Also clear legacy hardcoded `200_000` window placeholders on unlisted models even
            //   when partial telemetry already exists, while preserving verified catalog windows,
            //   non-placeholder windows, real usage counters, and every `timeline_items` row.
            if version > 0 && version < 6 {
                conn.execute_batch(
                    "UPDATE threads
                     SET context_used_tokens = 0, context_limit_tokens = 0
                     WHERE last_input_tokens IS NULL AND active_context_tokens_est IS NULL;",
                )
                .context("failed clearing unverified legacy context placeholders during v6 migration")?;

                let stale_rows: Vec<(String, String)> = {
                    let mut stmt = conn.prepare(
                        "SELECT id, model_id FROM threads WHERE context_limit_tokens = 200000",
                    )?;
                    let rows = stmt.query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                };
                let catalog = crate::domain::catalog_models();
                for (tid, model_id) in stale_rows {
                    let catalog_limit = catalog
                        .iter()
                        .find(|m| m.id == model_id)
                        .map(|m| m.context_limit);
                    match catalog_limit {
                        Some(200_000) => {}
                        Some(verified_limit) => {
                            conn.execute(
                                "UPDATE threads SET context_limit_tokens = ?1 WHERE id = ?2",
                                params![verified_limit as i64, tid],
                            )?;
                        }
                        None => {
                            conn.execute(
                                "UPDATE threads SET context_limit_tokens = 0 WHERE id = ?1",
                                params![tid],
                            )?;
                        }
                    }
                }
            }
            if version > 0 && version < 7 {
                conn.execute_batch(
                    r#"UPDATE projects
                       SET name = 'qioqio-control-plane'
                       WHERE name = 't3-control-plane';
                       UPDATE projects
                       SET root_path = replace(root_path, 't3-control-plane', 'qioqio-control-plane')
                       WHERE root_path LIKE '%t3-control-plane%';
                       UPDATE threads
                       SET title = 'Build GPUI desktop workspace'
                       WHERE title = 'Build GPUI desktop crate matching T3 Code UI';
                       UPDATE threads
                       SET workspace_strategy_json = replace(workspace_strategy_json, '"t3code/', '"qioqio/')
                       WHERE workspace_strategy_json LIKE '%"t3code/%';
                       UPDATE timeline_items
                       SET payload_json = replace(replace(payload_json, 'refs/t3/checkpoints/', 'refs/qioqio/checkpoints/'), 't3code/<slug>', 'qioqio/<slug>')
                       WHERE payload_json LIKE '%refs/t3/checkpoints/%' OR payload_json LIKE '%t3code/<slug>%';"#,
                )
                .context("failed migrating legacy t3 seed strings during v7 migration")?;
            }
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS thread_tasks (
                    id TEXT PRIMARY KEY NOT NULL,
                    thread_id TEXT NOT NULL,
                    position INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    status_json TEXT NOT NULL,
                    source_json TEXT NOT NULL,
                    detail TEXT NOT NULL DEFAULT '',
                    updated_at_ms INTEGER NOT NULL DEFAULT 0,
                    FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_thread_tasks_thread_pos
                    ON thread_tasks(thread_id, position);

                CREATE TABLE IF NOT EXISTS thread_milestones (
                    id TEXT PRIMARY KEY NOT NULL,
                    thread_id TEXT NOT NULL,
                    position INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    status_json TEXT NOT NULL,
                    source_json TEXT NOT NULL,
                    checkpoint_git_ref TEXT,
                    reached_at_ms INTEGER,
                    FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_thread_milestones_thread_pos
                    ON thread_milestones(thread_id, position);

                CREATE TABLE IF NOT EXISTS scheduled_tasks (
                    id TEXT PRIMARY KEY NOT NULL,
                    project_id TEXT NOT NULL DEFAULT '',
                    thread_id TEXT,
                    payload_json TEXT NOT NULL,
                    updated_at_ms INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_project
                    ON scheduled_tasks(project_id);
                CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_thread
                    ON scheduled_tasks(thread_id);
                "#,
            )
            .context("failed applying v11 summary & schedule tables migration")?;
            conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
            Self::record_audit(
                &conn,
                "MIGRATE",
                "Migrated schema to v11 (thread_tasks, thread_milestones, scheduled_tasks)",
            );
        }
        Ok(())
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

    pub fn seed_snapshot(&self, snapshot: &WorkspaceSnapshot) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        tx.execute("DELETE FROM diff_files", [])?;
        tx.execute("DELETE FROM timeline_items", [])?;
        tx.execute("DELETE FROM threads", [])?;
        tx.execute("DELETE FROM projects", [])?;

        for (idx, proj) in snapshot.projects.iter().enumerate() {
            tx.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order, module_overrides_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    proj.id,
                    proj.name,
                    proj.root_path,
                    proj.default_branch,
                    proj.git_remote,
                    i32::from(proj.collapsed),
                    idx as i64,
                    serde_json::to_string(&proj.module_overrides)?,
                ],
            )?;
        }

        for (idx, thread) in snapshot.threads.iter().enumerate() {
            tx.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                    last_input_tokens, last_turn_input_tokens, active_context_tokens_est,
                    pending_compaction_request_id, created_at_ms, archived, archived_at_ms,
                    module_overrides_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27)",
                params![
                    thread.id,
                    thread.project_id,
                    thread.title,
                    i32::from(thread.pinned),
                    serde_json::to_string(&thread.status)?,
                    serde_json::to_string(&thread.work_mode)?,
                    serde_json::to_string(&thread.workspace_strategy)?,
                    thread.model_id,
                    serde_json::to_string(&thread.reasoning_effort)?,
                    thread.context_used_tokens as i64,
                    thread.context_limit_tokens as i64,
                    thread.diff_added as i64,
                    thread.diff_removed as i64,
                    thread.updated_at,
                    i32::from(thread.unread),
                    idx as i64,
                    serde_json::to_string(&thread.agent_backend)?,
                    thread.last_activity_ms,
                    thread.pinned_at_ms,
                    thread.last_input_tokens.map(|v| v as i64),
                    thread.last_turn_input_tokens.map(|v| v as i64),
                    thread.active_context_tokens_est.map(|v| v as i64),
                    thread.pending_compaction_request_id,
                    if thread.created_at_ms > 0 { thread.created_at_ms } else { thread.last_activity_ms },
                    i32::from(thread.archived),
                    thread.archived_at_ms,
                    serde_json::to_string(&thread.module_overrides)?,
                ],
            )?;
        }

        for (thread_id, items) in &snapshot.timelines {
            for (pos, item) in items.iter().enumerate() {
                tx.execute(
                    "INSERT OR REPLACE INTO timeline_items (id, thread_id, position, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        format!("{thread_id}::{}", item.id()),
                        thread_id,
                        pos as i64,
                        serde_json::to_string(item)?,
                    ],
                )?;
            }
        }

        for (thread_id, files) in &snapshot.diffs {
            for file in files {
                tx.execute(
                    "INSERT OR REPLACE INTO diff_files (id, thread_id, file_path, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        format!("{thread_id}::{}", file.id),
                        thread_id,
                        file.path,
                        serde_json::to_string(file)?,
                    ],
                )?;
            }
        }

        tx.commit()?;
        Self::record_audit(
            &conn,
            "SEED",
            &format!(
                "Seeded {} projects, {} threads",
                snapshot.projects.len(),
                snapshot.threads.len()
            ),
        );
        Ok(())
    }

    pub fn load_workspace(&self) -> Result<Option<WorkspaceSnapshot>> {
        let conn = self.lock_conn()?;
        let mut proj_stmt = conn.prepare(
            "SELECT id, name, root_path, default_branch, git_remote, collapsed, module_overrides_json
             FROM projects ORDER BY sort_order ASC",
        )?;
        let projects: Vec<Project> = proj_stmt
            .query_map([], |row| {
                let raw_mods: String = row.get(6)?;
                let parsed_mods =
                    serde_json::from_str::<BTreeMap<String, bool>>(&raw_mods).unwrap_or_default();
                Ok(Project {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    root_path: row.get(2)?,
                    default_branch: row.get(3)?,
                    git_remote: row.get(4)?,
                    collapsed: row.get::<_, i32>(5)? != 0,
                    module_overrides: crate::domain::sanitize_module_overrides(&parsed_mods),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        if projects.is_empty() {
            return Ok(None);
        }

        let mut thread_stmt = conn.prepare(
            "SELECT id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, agent_backend_json, last_activity_ms, pinned_at_ms,
                    last_input_tokens, last_turn_input_tokens, active_context_tokens_est,
                    pending_compaction_request_id, created_at_ms, archived, archived_at_ms,
                    module_overrides_json
             FROM threads ORDER BY sort_order ASC",
        )?;
        let mut threads = Vec::new();
        let rows = thread_stmt.query_map([], |row| {
            Ok((
                (
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i32>(3)? != 0,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                ),
                (
                    row.get::<_, i64>(9)? as u64,
                    row.get::<_, i64>(10)? as u64,
                    row.get::<_, i64>(11)? as usize,
                    row.get::<_, i64>(12)? as usize,
                    row.get::<_, String>(13)?,
                    row.get::<_, i32>(14)? != 0,
                    row.get::<_, String>(15)?,
                    row.get::<_, i64>(16)?,
                    row.get::<_, i64>(17)?,
                    row.get::<_, Option<i64>>(18)?.map(|v| v.max(0) as u64),
                    row.get::<_, Option<i64>>(19)?.map(|v| v.max(0) as u64),
                    row.get::<_, Option<i64>>(20)?.map(|v| v.max(0) as u64),
                    row.get::<_, Option<String>>(21)?,
                    row.get::<_, i64>(22)?,
                    row.get::<_, i32>(23)? != 0,
                    row.get::<_, i64>(24)?,
                    row.get::<_, String>(25)?,
                ),
            ))
        })?;

        for row in rows {
            let (
                (
                    id,
                    project_id,
                    title,
                    pinned,
                    status_json,
                    work_mode_json,
                    strategy_json,
                    model_id,
                    effort_json,
                ),
                (
                    context_used_tokens,
                    context_limit_tokens,
                    diff_added,
                    diff_removed,
                    updated_at,
                    unread,
                    agent_backend_json,
                    last_activity_ms,
                    pinned_at_ms,
                    last_input_tokens,
                    last_turn_input_tokens,
                    active_context_tokens_est,
                    pending_compaction_request_id,
                    created_at_ms_raw,
                    archived,
                    archived_at_ms,
                    module_overrides_json,
                ),
            ) = row?;
            let agent_backend =
                serde_json::from_str::<AgentBackend>(&agent_backend_json).unwrap_or_default();
            let parsed_mods = serde_json::from_str::<BTreeMap<String, bool>>(&module_overrides_json)
                .unwrap_or_default();
            let created_at_ms = if created_at_ms_raw > 0 {
                created_at_ms_raw
            } else {
                last_activity_ms
            };
            threads.push(Thread {
                id,
                project_id,
                title,
                pinned,
                status: serde_json::from_str::<SessionStatus>(&status_json)?,
                work_mode: serde_json::from_str::<WorkMode>(&work_mode_json)?,
                workspace_strategy: serde_json::from_str::<WorkspaceStrategy>(&strategy_json)?,
                model_id,
                agent_backend,
                reasoning_effort: serde_json::from_str::<ReasoningEffort>(&effort_json)?,
                context_used_tokens,
                context_limit_tokens,
                last_input_tokens,
                last_turn_input_tokens,
                active_context_tokens_est,
                pending_compaction_request_id,
                diff_added,
                diff_removed,
                updated_at,
                created_at_ms,
                last_activity_ms,
                pinned_at_ms,
                archived,
                archived_at_ms,
                unread,
                module_overrides: crate::domain::sanitize_module_overrides(&parsed_mods),
            });
        }

        let mut timelines: HashMap<ThreadId, Vec<TimelineItem>> = HashMap::new();
        let mut tl_stmt = conn.prepare(
            "SELECT thread_id, payload_json FROM timeline_items ORDER BY position ASC",
        )?;
        let tl_rows = tl_stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in tl_rows {
            let (thread_id, payload) = row?;
            let item: TimelineItem = serde_json::from_str(&payload)?;
            timelines.entry(thread_id).or_default().push(item);
        }

        let mut diffs: HashMap<ThreadId, Vec<DiffFile>> = HashMap::new();
        let mut diff_stmt = conn.prepare("SELECT thread_id, payload_json FROM diff_files")?;
        let diff_rows = diff_stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in diff_rows {
            let (thread_id, payload) = row?;
            let file: DiffFile = serde_json::from_str(&payload)?;
            diffs.entry(thread_id).or_default().push(file);
        }

        let active_thread_id = threads.first().map(|t| t.id.clone());
        Self::record_audit(
            &conn,
            "LOAD",
            &format!("Loaded {} projects, {} threads", projects.len(), threads.len()),
        );

        Ok(Some(WorkspaceSnapshot {
            projects,
            threads,
            active_thread_id,
            timelines,
            diffs,
            queued_messages: HashMap::new(),
            open_diff_panel: false,
            open_terminal: false,
        }))
    }

    pub fn upsert_project(&self, project: &Project) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order, module_overrides_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, COALESCE((SELECT MAX(sort_order) + 1 FROM projects), 0), ?7)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                root_path = excluded.root_path,
                default_branch = excluded.default_branch,
                git_remote = excluded.git_remote,
                collapsed = excluded.collapsed,
                module_overrides_json = excluded.module_overrides_json",
            params![
                project.id,
                project.name,
                project.root_path,
                project.default_branch,
                project.git_remote,
                i32::from(project.collapsed),
                serde_json::to_string(&project.module_overrides)?,
            ],
        )?;
        Self::record_audit(&conn, "UPSERT_PROJECT", &project.id);
        Ok(())
    }

    pub fn delete_project(&self, project_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM projects WHERE id = ?1", params![project_id])?;
        Self::record_audit(&conn, "DELETE_PROJECT", project_id);
        Ok(())
    }

    pub fn upsert_thread(&self, thread: &Thread) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO threads (
                id, project_id, title, pinned, status_json, work_mode_json,
                workspace_strategy_json, model_id, reasoning_effort_json,
                context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                last_input_tokens, last_turn_input_tokens, active_context_tokens_est,
                pending_compaction_request_id, created_at_ms, archived, archived_at_ms,
                module_overrides_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                pinned = excluded.pinned,
                status_json = excluded.status_json,
                work_mode_json = excluded.work_mode_json,
                workspace_strategy_json = excluded.workspace_strategy_json,
                model_id = excluded.model_id,
                reasoning_effort_json = excluded.reasoning_effort_json,
                context_used_tokens = excluded.context_used_tokens,
                context_limit_tokens = excluded.context_limit_tokens,
                diff_added = excluded.diff_added,
                diff_removed = excluded.diff_removed,
                updated_at = excluded.updated_at,
                unread = excluded.unread,
                agent_backend_json = excluded.agent_backend_json,
                last_activity_ms = excluded.last_activity_ms,
                pinned_at_ms = excluded.pinned_at_ms,
                last_input_tokens = excluded.last_input_tokens,
                last_turn_input_tokens = excluded.last_turn_input_tokens,
                active_context_tokens_est = excluded.active_context_tokens_est,
                pending_compaction_request_id = excluded.pending_compaction_request_id,
                created_at_ms = CASE WHEN threads.created_at_ms > 0 THEN threads.created_at_ms ELSE excluded.created_at_ms END,
                archived = excluded.archived,
                archived_at_ms = excluded.archived_at_ms,
                module_overrides_json = excluded.module_overrides_json",
            params![
                thread.id,
                thread.project_id,
                thread.title,
                i32::from(thread.pinned),
                serde_json::to_string(&thread.status)?,
                serde_json::to_string(&thread.work_mode)?,
                serde_json::to_string(&thread.workspace_strategy)?,
                thread.model_id,
                serde_json::to_string(&thread.reasoning_effort)?,
                thread.context_used_tokens as i64,
                thread.context_limit_tokens as i64,
                thread.diff_added as i64,
                thread.diff_removed as i64,
                thread.updated_at,
                i32::from(thread.unread),
                serde_json::to_string(&thread.agent_backend)?,
                thread.last_activity_ms,
                thread.pinned_at_ms,
                thread.last_input_tokens.map(|v| v as i64),
                thread.last_turn_input_tokens.map(|v| v as i64),
                thread.active_context_tokens_est.map(|v| v as i64),
                thread.pending_compaction_request_id,
                if thread.created_at_ms > 0 { thread.created_at_ms } else { thread.last_activity_ms },
                i32::from(thread.archived),
                thread.archived_at_ms,
                serde_json::to_string(&thread.module_overrides)?,
            ],
        )?;
        Self::record_audit(&conn, "UPSERT_THREAD", &thread.id);
        Ok(())
    }

    pub fn delete_thread(&self, thread_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM threads WHERE id = ?1", params![thread_id])?;
        Self::record_audit(&conn, "DELETE_THREAD", thread_id);
        Ok(())
    }

    pub fn replace_thread_timeline(&self, thread_id: &str, items: &[TimelineItem]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM timeline_items WHERE thread_id = ?1",
            params![thread_id],
        )?;
        for (pos, item) in items.iter().enumerate() {
            tx.execute(
                "INSERT OR REPLACE INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    format!("{thread_id}::{}", item.id()),
                    thread_id,
                    pos as i64,
                    serde_json::to_string(item)?,
                ],
            )?;
        }
        tx.commit()?;
        Self::record_audit(&conn, "SYNC_TIMELINE", thread_id);
        Ok(())
    }

    /// Atomically persists both a thread metadata update and its full timeline projection inside
    /// a single SQLite transaction so partial failure never leaves thread usage and timeline cards
    /// out of sync.
    pub fn commit_thread_and_timeline(&self, thread: &Thread, items: &[TimelineItem]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO threads (
                id, project_id, title, pinned, status_json, work_mode_json,
                workspace_strategy_json, model_id, reasoning_effort_json,
                context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                last_input_tokens, last_turn_input_tokens, active_context_tokens_est,
                pending_compaction_request_id, created_at_ms, archived, archived_at_ms,
                module_overrides_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)
             ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                pinned = excluded.pinned,
                status_json = excluded.status_json,
                work_mode_json = excluded.work_mode_json,
                workspace_strategy_json = excluded.workspace_strategy_json,
                model_id = excluded.model_id,
                reasoning_effort_json = excluded.reasoning_effort_json,
                context_used_tokens = excluded.context_used_tokens,
                context_limit_tokens = excluded.context_limit_tokens,
                diff_added = excluded.diff_added,
                diff_removed = excluded.diff_removed,
                updated_at = excluded.updated_at,
                unread = excluded.unread,
                agent_backend_json = excluded.agent_backend_json,
                last_activity_ms = excluded.last_activity_ms,
                pinned_at_ms = excluded.pinned_at_ms,
                last_input_tokens = excluded.last_input_tokens,
                last_turn_input_tokens = excluded.last_turn_input_tokens,
                active_context_tokens_est = excluded.active_context_tokens_est,
                pending_compaction_request_id = excluded.pending_compaction_request_id,
                created_at_ms = CASE WHEN threads.created_at_ms > 0 THEN threads.created_at_ms ELSE excluded.created_at_ms END,
                archived = excluded.archived,
                archived_at_ms = excluded.archived_at_ms,
                module_overrides_json = excluded.module_overrides_json",
            params![
                thread.id,
                thread.project_id,
                thread.title,
                i32::from(thread.pinned),
                serde_json::to_string(&thread.status)?,
                serde_json::to_string(&thread.work_mode)?,
                serde_json::to_string(&thread.workspace_strategy)?,
                thread.model_id,
                serde_json::to_string(&thread.reasoning_effort)?,
                thread.context_used_tokens as i64,
                thread.context_limit_tokens as i64,
                thread.diff_added as i64,
                thread.diff_removed as i64,
                thread.updated_at,
                i32::from(thread.unread),
                serde_json::to_string(&thread.agent_backend)?,
                thread.last_activity_ms,
                thread.pinned_at_ms,
                thread.last_input_tokens.map(|v| v as i64),
                thread.last_turn_input_tokens.map(|v| v as i64),
                thread.active_context_tokens_est.map(|v| v as i64),
                thread.pending_compaction_request_id,
                if thread.created_at_ms > 0 { thread.created_at_ms } else { thread.last_activity_ms },
                i32::from(thread.archived),
                thread.archived_at_ms,
                serde_json::to_string(&thread.module_overrides)?,
            ],
        )?;
        tx.execute(
            "DELETE FROM timeline_items WHERE thread_id = ?1",
            params![thread.id],
        )?;
        for (pos, item) in items.iter().enumerate() {
            tx.execute(
                "INSERT OR REPLACE INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    format!("{}::{}", thread.id, item.id()),
                    thread.id,
                    pos as i64,
                    serde_json::to_string(item)?,
                ],
            )?;
        }
        tx.commit()?;
        Self::record_audit(&conn, "COMMIT_THREAD_TIMELINE", &thread.id);
        Ok(())
    }

    pub fn reset_all(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute_batch(
            "DELETE FROM diff_files; DELETE FROM timeline_items; DELETE FROM threads; DELETE FROM projects;",
        )?;
        Self::record_audit(&conn, "RESET", "Cleared all workspace tables");
        Ok(())
    }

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
    pub async fn seed_snapshot_async(&self, snapshot: WorkspaceSnapshot) -> Result<()> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.seed_snapshot(&snapshot))
            .await
            .context("tokio spawn_blocking panicked")?
    }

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
mod tests {
    use super::*;
    use crate::domain::{PresetId, build_preset_snapshot};

    #[test]
    fn sqlite_wal_file_migrations_and_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("desktop_test.db");
        let db = DesktopDb::open_file(&db_path).expect("open file db");

        let snap = build_preset_snapshot(PresetId::MultiFileDiffAndCheckpoints);
        db.seed_snapshot(&snap).expect("seed snapshot");

        let stats = db.stats().expect("stats");
        assert_eq!(stats.journal_mode.to_lowercase(), "wal");
        assert_eq!(stats.projects, snap.projects.len());
        assert_eq!(stats.threads, snap.threads.len());
        assert!(stats.timeline_items > 0);
        assert!(stats.diff_files > 0);

        let loaded = db.load_workspace().expect("load").expect("non-empty");
        assert_eq!(loaded.projects.len(), snap.projects.len());
        assert_eq!(loaded.threads.len(), snap.threads.len());
        for (orig, got) in snap.threads.iter().zip(loaded.threads.iter()) {
            assert_eq!(got.agent_backend, orig.agent_backend);
        }

        let mut updated = loaded.threads[0].clone();
        updated.agent_backend = AgentBackend::AcpClaudeCode;
        db.upsert_thread(&updated).expect("upsert updated backend");
        let reloaded = db.load_workspace().expect("reload").expect("non-empty");
        assert_eq!(
            reloaded
                .threads
                .iter()
                .find(|t| t.id == updated.id)
                .expect("updated thread")
                .agent_backend,
            AgentBackend::AcpClaudeCode
        );

        let first_id = loaded.threads[0].id.clone();
        db.delete_thread(&first_id).expect("delete thread");
        let after_del = db.stats().expect("stats after delete");
        assert_eq!(after_del.threads, snap.threads.len() - 1);

        db.reset_all().expect("reset");
        let empty = db.load_workspace().expect("load empty");
        assert!(empty.is_none());
    }

    #[tokio::test]
    async fn tokio_async_seed_all_presets() {
        let db = DesktopDb::open_in_memory().expect("in-memory db");
        for preset in PresetId::ALL {
            let snap = build_preset_snapshot(preset);
            db.seed_snapshot_async(snap.clone()).await.expect("async seed");
            let stats = db.stats().expect("stats");
            assert_eq!(stats.projects, snap.projects.len());
            assert_eq!(stats.threads, snap.threads.len());
        }
    }

    #[test]
    fn v1_sqlite_database_upgrades_cleanly_to_v2_with_native_agent_backend() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("legacy_v1.db");
        {
            let conn = Connection::open(&db_path).expect("open v1 db");
            conn.execute_batch(MIGRATION_0001).expect("seed v1 schema");
            conn.execute_batch("PRAGMA user_version = 1;")
                .expect("set v1 user_version");
            conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('p1', 'Proj', '/tmp/p', 'main', '', 0, 0)",
                [],
            )
            .expect("insert project");
            let strategy_json =
                serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order
                 ) VALUES ('t1', 'p1', 'Legacy v1 thread', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"medium\"',
                           0, 200000, 0, 0, '1d', 0, 0)",
                params![strategy_json],
            )
            .expect("insert v1 thread");
        }
        let db = DesktopDb::open_file(&db_path).expect("upgrade v1 -> v2");
        let loaded = db
            .load_workspace()
            .expect("load upgraded")
            .expect("non-empty");
        assert_eq!(loaded.threads.len(), 1);
        assert_eq!(loaded.threads[0].agent_backend, AgentBackend::Native);
    }

    #[test]
    fn timeline_handoff_and_legacy_assistant_turn_roundtrip() {
        use crate::domain::HandoffStatus;

        let db = DesktopDb::open_in_memory().expect("in-memory db");
        let snap = build_preset_snapshot(PresetId::IdleWorkspace);
        db.seed_snapshot(&snap).expect("seed");
        let tid = snap.threads[0].id.clone();

        let items = vec![
            TimelineItem::SessionHandoff {
                id: "handoff-1".into(),
                from_backend: AgentBackend::AcpClaudeCode,
                to_backend: AgentBackend::AcpCodex,
                source_thread_id: "src-1".into(),
                source_title: "Rate limiter review".into(),
                message_count: 2,
                turn_count: 1,
                payload: "Internal compressed context".into(),
                status: HandoffStatus::Delivered,
                timestamp: "10:30".into(),
                expanded: false,
            },
            TimelineItem::AssistantTurn {
                id: "turn-codex-1".into(),
                model_id: "gpt-5.3-codex".into(),
                agent_backend: Some(AgentBackend::AcpCodex),
                thinking: None,
                work_log: vec![],
                work_log_collapsed: false,
                markdown: "Done".into(),
                segments: Vec::new(),
                is_streaming: false,
                duration_ms: 420,
                tokens_in: 12,
                tokens_out: 6,
                cached_tokens: 0,
                cost_usd: 0.0,
            },
        ];
        db.replace_thread_timeline(&tid, &items)
            .expect("replace timeline");

        // Legacy AssistantTurn without `agent_backend` field deserializes cleanly with `None`.
        let legacy_json = r#"{"kind":"assistant_turn","id":"turn-old","model_id":"claude-sonnet-4-5","thinking":null,"work_log":[],"work_log_collapsed":false,"markdown":"legacy","is_streaming":false,"duration_ms":10,"tokens_in":1,"tokens_out":1,"cached_tokens":0,"cost_usd":0.0}"#;
        let legacy_item: TimelineItem =
            serde_json::from_str(legacy_json).expect("legacy assistant turn parses");
        assert!(matches!(
            legacy_item,
            TimelineItem::AssistantTurn {
                agent_backend: None,
                ..
            }
        ));

        let loaded = db.load_workspace().expect("load").expect("non-empty");
        let reloaded = loaded.timelines.get(&tid).expect("reloaded timeline");
        assert_eq!(reloaded.len(), 2);
        assert!(matches!(
            &reloaded[0],
            TimelineItem::SessionHandoff {
                from_backend: AgentBackend::AcpClaudeCode,
                to_backend: AgentBackend::AcpCodex,
                status: HandoffStatus::Delivered,
                expanded: false,
                ..
            }
        ));
        assert!(matches!(
            &reloaded[1],
            TimelineItem::AssistantTurn {
                agent_backend: Some(AgentBackend::AcpCodex),
                ..
            }
        ));
    }

    #[test]
    fn v3_sqlite_migration_clears_unverified_placeholders_while_preserving_timeline_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("legacy_v3.db");
        let raw_payload = serde_json::to_string(&TimelineItem::UserMessage {
            id: "u-legacy-1".into(),
            text: "Legacy v3 user prompt must remain untouched".into(),
            chips: Vec::new(),
            timestamp: "09:15".into(),
        })
        .expect("serialize payload");
        {
            let conn = Connection::open(&db_path).expect("open v3 db");
            conn.execute_batch(MIGRATION_0001).expect("seed v1");
            conn.execute_batch(
                "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
                 ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 3;",
            )
            .expect("upgrade to v3");
            conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('p-v3', 'LegacyProj', '/tmp/legacy', 'main', '', 0, 0)",
                [],
            )
            .expect("insert project");
            let strategy_json =
                serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms
                 ) VALUES ('t-v3', 'p-v3', 'Legacy v3 thread', 0, '\"idle\"', '\"act\"',
                           ?1, 'custom/local-unknown-model', '\"medium\"',
                           4200, 200000, 0, 0, '2d', 0, 0, '\"Native\"', 1000, 0)",
                params![strategy_json],
            )
            .expect("insert v3 thread with placeholder 4200/200000");
            conn.execute(
                "INSERT INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES ('t-v3::u-legacy-1', 't-v3', 0, ?1)",
                params![raw_payload],
            )
            .expect("insert v3 timeline row");
        }

        let db = DesktopDb::open_file(&db_path).expect("migrate v3 -> v5");
        let loaded = db.load_workspace().expect("load").expect("non-empty");
        let th = loaded
            .threads
            .iter()
            .find(|t| t.id == "t-v3")
            .expect("migrated thread");
        assert_eq!(th.context_used_tokens, 0, "placeholder 4200 must be cleared");
        assert_eq!(th.context_limit_tokens, 0, "placeholder 200000 must be cleared");
        assert_eq!(th.last_input_tokens, None);
        assert_eq!(th.last_turn_input_tokens, None);
        assert_eq!(th.active_context_tokens_est, None);
        let usage = th.context_usage_view();
        assert_eq!(usage.source, crate::domain::ContextUsageSource::Unknown);
        assert_eq!(usage.limit_tokens, None);
        assert_eq!(usage.percent, None);

        // Verify original timeline_items payload JSON is preserved byte-for-byte
        let conn = Connection::open(&db_path).expect("reopen raw conn");
        let stored_payload: String = conn
            .query_row(
                "SELECT payload_json FROM timeline_items WHERE id = 't-v3::u-legacy-1'",
                [],
                |row| row.get(0),
            )
            .expect("select raw payload");
        assert_eq!(stored_payload, raw_payload);
    }

    #[test]
    fn v4_sqlite_migration_clears_stale_200k_on_unlisted_model_even_with_partial_telemetry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("legacy_v4.db");
        let raw_payload = serde_json::to_string(&TimelineItem::UserMessage {
            id: "u-v4-1".into(),
            text: "Legacy v4 user message must survive untouched".into(),
            chips: Vec::new(),
            timestamp: "10:42".into(),
        })
        .expect("serialize payload");
        {
            let conn = Connection::open(&db_path).expect("open v4 db");
            conn.execute_batch(MIGRATION_0001).expect("seed v1");
            conn.execute_batch(
                "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
                 ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN last_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN last_turn_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN active_context_tokens_est INTEGER;
                 PRAGMA user_version = 4;",
            )
            .expect("upgrade to v4");
            conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('p-v4', 'LegacyV4Proj', '/tmp/legacy-v4', 'main', '', 0, 0)",
                [],
            )
            .expect("insert project");
            let strategy_json =
                serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");

            // Thread A: unlisted model with partial real telemetry (`last_input_tokens = 321`) + stale placeholder 200_000
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                    last_input_tokens, last_turn_input_tokens, active_context_tokens_est
                 ) VALUES ('t-v4-unlisted', 'p-v4', 'Unlisted v4', 0, '\"idle\"', '\"act\"',
                           ?1, 'custom/unlisted-v4', '\"medium\"',
                           321, 200000, 0, 0, '1h', 0, 0, '\"Native\"', 2000, 0,
                           321, NULL, NULL)",
                params![strategy_json],
            )
            .expect("insert unlisted v4 thread");

            // Thread B: known catalog model whose verified context window IS 200_000 -> MUST be preserved
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                    last_input_tokens, last_turn_input_tokens, active_context_tokens_est
                 ) VALUES ('t-v4-claude', 'p-v4', 'Catalog Claude', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"medium\"',
                           500, 200000, 0, 0, '1h', 0, 1, '\"Native\"', 2001, 0,
                           500, 500, 620)",
                params![strategy_json],
            )
            .expect("insert catalog v4 thread");

            // Thread C: unlisted model with a non-placeholder runtime-reported window (65_536) -> MUST be preserved
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                    last_input_tokens, last_turn_input_tokens, active_context_tokens_est
                 ) VALUES ('t-v4-custom-win', 'p-v4', 'Reported 64k', 0, '\"idle\"', '\"act\"',
                           ?1, 'custom/reported-64k', '\"medium\"',
                           410, 65536, 0, 0, '1h', 0, 2, '\"Native\"', 2002, 0,
                           410, 410, 480)",
                params![strategy_json],
            )
            .expect("insert reported-window v4 thread");

            conn.execute(
                "INSERT INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES ('t-v4-unlisted::u-v4-1', 't-v4-unlisted', 0, ?1)",
                params![raw_payload],
            )
            .expect("insert v4 timeline row");
        }

        let db = DesktopDb::open_file(&db_path).expect("migrate v4 -> v6");
        let loaded = db.load_workspace().expect("load").expect("non-empty");

        let th_unlisted = loaded
            .threads
            .iter()
            .find(|t| t.id == "t-v4-unlisted")
            .expect("unlisted thread");
        assert_eq!(
            th_unlisted.context_limit_tokens, 0,
            "unlisted v4 thread must clear unverified 200_000 placeholder even with partial telemetry"
        );
        assert_eq!(
            th_unlisted.last_input_tokens,
            Some(321),
            "real last_input_tokens telemetry must be preserved"
        );
        let usage_unlisted = th_unlisted.context_usage_view();
        assert_eq!(usage_unlisted.limit_tokens, None);
        assert_eq!(usage_unlisted.percent, None);

        let th_claude = loaded
            .threads
            .iter()
            .find(|t| t.id == "t-v4-claude")
            .expect("claude thread");
        assert_eq!(
            th_claude.context_limit_tokens, 200_000,
            "verified catalog 200_000 window must be preserved"
        );
        assert_eq!(th_claude.last_input_tokens, Some(500));
        assert_eq!(th_claude.active_context_tokens_est, Some(620));

        let th_custom = loaded
            .threads
            .iter()
            .find(|t| t.id == "t-v4-custom-win")
            .expect("custom-win thread");
        assert_eq!(
            th_custom.context_limit_tokens, 65_536,
            "non-placeholder runtime-reported window must be preserved"
        );

        let conn = Connection::open(&db_path).expect("reopen raw conn");
        let stored_payload: String = conn
            .query_row(
                "SELECT payload_json FROM timeline_items WHERE id = 't-v4-unlisted::u-v4-1'",
                [],
                |row| row.get(0),
            )
            .expect("select raw payload");
        assert_eq!(stored_payload, raw_payload);
    }

    #[test]
    fn v6_migration_updates_legacy_seed_branding_while_preserving_custom_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("legacy_v6.db");
        let custom_strategy =
            serde_json::to_string(&WorkspaceStrategy::Worktree {
                branch: "custom/my-branch".into(),
                path: ".worktrees/my-branch".into(),
            })
            .expect("custom strategy");
        let legacy_strategy =
            serde_json::to_string(&WorkspaceStrategy::Worktree {
                branch: "t3code/gpui-desktop".into(),
                path: ".worktrees/gpui-desktop".into(),
            })
            .expect("legacy strategy");
        let legacy_cp = serde_json::to_string(&TimelineItem::CheckpointMarker {
            id: "cp-legacy".into(),
            turn_index: 2,
            git_ref: "refs/t3/checkpoints/turn-2".into(),
            files_changed: 1,
            added: 5,
            removed: 2,
            summary: "legacy checkpoint".into(),
        })
        .expect("cp payload");
        let custom_msg = serde_json::to_string(&TimelineItem::UserMessage {
            id: "u-custom".into(),
            text: "Keep my custom branch & note intact".into(),
            chips: Vec::new(),
            timestamp: "09:01".into(),
        })
        .expect("custom msg");

        {
            let conn = Connection::open(&db_path).expect("open v6 db");
            conn.execute_batch(MIGRATION_0001).expect("seed v1");
            conn.execute_batch(
                "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
                 ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN last_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN last_turn_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN active_context_tokens_est INTEGER;
                 ALTER TABLE threads ADD COLUMN pending_compaction_request_id TEXT;
                 PRAGMA user_version = 6;",
            )
            .expect("upgrade to v6");

            conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('proj-legacy', 't3-control-plane', '~/workspace/t3-control-plane', 'main', '', 0, 0)",
                [],
            )
            .expect("insert legacy project");
            conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('proj-custom', 'my-app', '~/workspace/my-app', 'main', '', 0, 1)",
                [],
            )
            .expect("insert custom project");

            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms
                 ) VALUES ('th-legacy', 'proj-legacy', 'Build GPUI desktop crate matching T3 Code UI', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"high\"', 0, 200000, 0, 0, '1m', 0, 0, '\"Native\"', 1000, 0)",
                params![legacy_strategy],
            )
            .expect("insert legacy thread");
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms
                 ) VALUES ('th-custom', 'proj-custom', 'My custom thread', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"high\"', 0, 200000, 0, 0, '2m', 0, 1, '\"Native\"', 900, 0)",
                params![custom_strategy],
            )
            .expect("insert custom thread");

            conn.execute(
                "INSERT INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES ('th-legacy::cp-legacy', 'th-legacy', 0, ?1)",
                params![legacy_cp],
            )
            .expect("insert legacy cp");
            conn.execute(
                "INSERT INTO timeline_items (id, thread_id, position, payload_json)
                 VALUES ('th-custom::u-custom', 'th-custom', 0, ?1)",
                params![custom_msg],
            )
            .expect("insert custom msg");
        }

        let db = DesktopDb::open_file(&db_path).expect("migrate v6 -> v7");
        let loaded = db.load_workspace().expect("load").expect("non-empty");

        let legacy_proj = loaded
            .projects
            .iter()
            .find(|p| p.id == "proj-legacy")
            .expect("legacy proj");
        assert_eq!(legacy_proj.name, "qioqio-control-plane");
        assert_eq!(legacy_proj.root_path, "~/workspace/qioqio-control-plane");

        let custom_proj = loaded
            .projects
            .iter()
            .find(|p| p.id == "proj-custom")
            .expect("custom proj");
        assert_eq!(custom_proj.name, "my-app");

        let legacy_th = loaded
            .threads
            .iter()
            .find(|t| t.id == "th-legacy")
            .expect("legacy thread");
        assert_eq!(legacy_th.title, "Build GPUI desktop workspace");
        assert_eq!(
            legacy_th.workspace_strategy,
            WorkspaceStrategy::Worktree {
                branch: "qioqio/gpui-desktop".into(),
                path: ".worktrees/gpui-desktop".into(),
            }
        );

        let custom_th = loaded
            .threads
            .iter()
            .find(|t| t.id == "th-custom")
            .expect("custom thread");
        assert_eq!(custom_th.title, "My custom thread");
        assert_eq!(
            custom_th.workspace_strategy,
            WorkspaceStrategy::Worktree {
                branch: "custom/my-branch".into(),
                path: ".worktrees/my-branch".into(),
            }
        );

        let cp_items = loaded.timelines.get("th-legacy").expect("legacy timeline");
        match &cp_items[0] {
            TimelineItem::CheckpointMarker { git_ref, .. } => {
                assert_eq!(git_ref, "refs/qioqio/checkpoints/turn-2");
            }
            other => panic!("unexpected timeline item: {other:?}"),
        }

        let custom_items = loaded.timelines.get("th-custom").expect("custom timeline");
        match &custom_items[0] {
            TimelineItem::UserMessage { text, .. } => {
                assert_eq!(text, "Keep my custom branch & note intact");
            }
            other => panic!("unexpected timeline item: {other:?}"),
        }
    }

    #[test]
    fn v8_to_v9_migration_adds_archive_columns_and_roundtrips_archived_threads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("legacy_v8.db");
        let strategy_json =
            serde_json::to_string(&WorkspaceStrategy::Local).expect("serialize strategy");
        {
            let conn = Connection::open(&db_path).expect("open v8 db");
            conn.execute_batch(MIGRATION_0001).expect("seed v1");
            conn.execute_batch(
                "ALTER TABLE threads ADD COLUMN agent_backend_json TEXT NOT NULL DEFAULT '\"Native\"';
                 ALTER TABLE threads ADD COLUMN last_activity_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN pinned_at_ms INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE threads ADD COLUMN last_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN last_turn_input_tokens INTEGER;
                 ALTER TABLE threads ADD COLUMN active_context_tokens_est INTEGER;
                 ALTER TABLE threads ADD COLUMN pending_compaction_request_id TEXT;
                 ALTER TABLE threads ADD COLUMN created_at_ms INTEGER NOT NULL DEFAULT 0;
                 PRAGMA user_version = 8;",
            )
            .expect("upgrade to v8");
            conn.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order)
                 VALUES ('p-v8', 'ArchiveProj', '/tmp/archive-proj', 'main', '', 0, 0)",
                [],
            )
            .expect("insert project");
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, pinned, status_json, work_mode_json,
                    workspace_strategy_json, model_id, reasoning_effort_json,
                    context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                    updated_at, unread, sort_order, agent_backend_json, last_activity_ms,
                    pinned_at_ms, created_at_ms
                 ) VALUES ('t-v8', 'p-v8', 'Pre-archive thread', 0, '\"idle\"', '\"act\"',
                           ?1, 'claude-sonnet-4-5', '\"medium\"',
                           0, 200000, 0, 0, '5m', 0, 0, '\"Native\"', 1700000000000, 0, 1700000000000)",
                params![strategy_json],
            )
            .expect("insert v8 thread");
        }

        let db = DesktopDb::open_file(&db_path).expect("migrate v8 -> v9");
        let loaded = db.load_workspace().expect("load").expect("non-empty");
        let mut th = loaded
            .threads
            .into_iter()
            .find(|t| t.id == "t-v8")
            .expect("migrated thread");
        assert!(!th.archived, "migrated v8 threads must default to unarchived");
        assert_eq!(th.archived_at_ms, 0);

        // Persist archived state and reload from disk to verify v9 round-trip.
        th.archived = true;
        th.archived_at_ms = 1_760_000_000_123;
        db.upsert_thread(&th).expect("persist archived state");
        drop(db);

        let reopened = DesktopDb::open_file(&db_path).expect("reopen v9 db");
        let reloaded = reopened.load_workspace().expect("reload").expect("non-empty");
        let persisted = reloaded
            .threads
            .iter()
            .find(|t| t.id == "t-v8")
            .expect("reloaded thread");
        assert!(persisted.archived);
        assert_eq!(persisted.archived_at_ms, 1_760_000_000_123);
    }
}
