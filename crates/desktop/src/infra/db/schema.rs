//! Schema initialization and ordered migrations for the desktop database.

use anyhow::{Context, Result};
use rusqlite::params;

use super::DesktopDb;

const SCHEMA_VERSION: i32 = 24;
pub(super) const MIGRATION_0001: &str = include_str!("../../../migrations/0001_init.sql");

impl DesktopDb {
    pub(super) fn configure_and_migrate(&self, enable_wal: bool) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.busy_timeout(std::time::Duration::from_millis(5_000))
            .context("failed configuring sqlite busy_timeout")?;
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
            let mut has_thread_module_opts_col = false;
            let mut has_thread_scenario_col = false;
            let mut has_thread_room_config_col = false;
            let mut has_thread_title_source_col = false;
            let mut has_thread_synced_head_col = false;
            let mut has_thread_resume_pending_col = false;
            let mut has_project_modules_col = false;
            let mut has_project_module_opts_col = false;
            let mut has_project_remote_host_col = false;
            {
                let mut stmt = conn.prepare("PRAGMA table_info(projects);")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let name: String = row.get(1)?;
                    if name == "module_overrides_json" {
                        has_project_modules_col = true;
                    } else if name == "module_option_overrides_json" {
                        has_project_module_opts_col = true;
                    } else if name == "remote_host_id" {
                        has_project_remote_host_col = true;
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
                        "module_option_overrides_json" => has_thread_module_opts_col = true,
                        "scenario_id" => has_thread_scenario_col = true,
                        "room_config_json" => has_thread_room_config_col = true,
                        "title_source" => has_thread_title_source_col = true,
                        "synced_event_head_id" => has_thread_synced_head_col = true,
                        "resume_pending" => has_thread_resume_pending_col = true,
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
            if !has_project_module_opts_col {
                conn.execute_batch(
                    "ALTER TABLE projects ADD COLUMN module_option_overrides_json TEXT NOT NULL DEFAULT '{}';",
                )
                .context("failed adding module_option_overrides_json column to projects")?;
            }
            if !has_project_remote_host_col {
                conn.execute_batch("ALTER TABLE projects ADD COLUMN remote_host_id TEXT;")
                    .context("failed adding remote_host_id column to projects")?;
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
            if !has_thread_module_opts_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN module_option_overrides_json TEXT NOT NULL DEFAULT '{}';",
                )
                .context("failed adding module_option_overrides_json column to threads")?;
            }
            if !has_thread_scenario_col {
                conn.execute_batch("ALTER TABLE threads ADD COLUMN scenario_id TEXT;")
                    .context("failed adding scenario_id column to threads")?;
            }
            if !has_thread_room_config_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN room_config_json TEXT NOT NULL DEFAULT '';",
                )
                .context("failed adding room_config_json column to threads")?;
            }
            if !has_thread_title_source_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN title_source TEXT NOT NULL DEFAULT 'auto_generated';",
                )
                .context("failed adding title_source column to threads")?;
            }
            if !has_thread_synced_head_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN synced_event_head_id TEXT;",
                )
                .context("failed adding synced_event_head_id column to threads")?;
            }
            if !has_thread_resume_pending_col {
                conn.execute_batch(
                    "ALTER TABLE threads ADD COLUMN resume_pending INTEGER NOT NULL DEFAULT 0;",
                )
                .context("failed adding resume_pending column to threads")?;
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

                CREATE TABLE IF NOT EXISTS child_conversation_views (
                    parent_id TEXT NOT NULL,
                    turn_id TEXT NOT NULL,
                    call_id TEXT NOT NULL,
                    payload_json TEXT NOT NULL,
                    PRIMARY KEY (parent_id, turn_id, call_id),
                    FOREIGN KEY (parent_id) REFERENCES threads(id) DEFERRABLE INITIALLY DEFERRED
                );

                CREATE TABLE IF NOT EXISTS local_schedule_runs (
                    run_id TEXT PRIMARY KEY NOT NULL,
                    started_at_ms INTEGER NOT NULL,
                    payload_json TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS schedule_review_links (
                    run_id TEXT PRIMARY KEY NOT NULL,
                    payload_json TEXT NOT NULL,
                    created_at_ms INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS desktop_schedule_owners (
                    schedule_id TEXT PRIMARY KEY NOT NULL,
                    endpoint TEXT NOT NULL,
                    pending INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE IF NOT EXISTS schedule_receipt_outbox (
                    endpoint TEXT NOT NULL,
                    schedule_id TEXT NOT NULL,
                    run_id TEXT NOT NULL,
                    receipt_json TEXT NOT NULL,
                    PRIMARY KEY (endpoint, schedule_id, run_id)
                );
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

                CREATE TABLE IF NOT EXISTS web_tabs (
                    id TEXT PRIMARY KEY NOT NULL,
                    thread_id TEXT NOT NULL,
                    position INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    title TEXT NOT NULL DEFAULT '',
                    incognito INTEGER NOT NULL DEFAULT 0,
                    zoom_factor REAL NOT NULL DEFAULT 1.0,
                    last_snapshot_png BLOB,
                    last_active_ms INTEGER NOT NULL DEFAULT 0,
                    updated_at_ms INTEGER NOT NULL DEFAULT 0,
                    FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_web_tabs_thread_pos
                    ON web_tabs(thread_id, position);

                CREATE TABLE IF NOT EXISTS live_views (
                    id TEXT PRIMARY KEY NOT NULL,
                    thread_id TEXT NOT NULL,
                    position INTEGER NOT NULL,
                    title TEXT NOT NULL DEFAULT '',
                    subtitle TEXT NOT NULL DEFAULT '',
                    url TEXT NOT NULL,
                    source TEXT NOT NULL DEFAULT 'auto_discovered',
                    created_at_ms INTEGER NOT NULL DEFAULT 0,
                    updated_at_ms INTEGER NOT NULL DEFAULT 0,
                    FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_live_views_thread_pos
                    ON live_views(thread_id, position);

                CREATE TABLE IF NOT EXISTS room_private_turns (
                    thread_id TEXT NOT NULL,
                    member_id TEXT NOT NULL,
                    position INTEGER NOT NULL,
                    payload_json TEXT NOT NULL,
                    PRIMARY KEY (thread_id, member_id, position),
                    FOREIGN KEY (thread_id) REFERENCES threads(id) ON DELETE CASCADE
                );
                CREATE INDEX IF NOT EXISTS idx_room_private_turns_thread_member
                    ON room_private_turns(thread_id, member_id, position);
                "#,
            )
            .context("failed applying v11..v24 tables migration")?;
            if version < 22 {
                conn.execute_batch(
                    r#"
                    INSERT OR IGNORE INTO live_views (id, thread_id, position, title, subtitle, url, source, created_at_ms, updated_at_ms)
                    SELECT 'lv-' || id, thread_id, position, title, '', url, 'auto_discovered', last_active_ms, updated_at_ms
                    FROM web_tabs
                    WHERE url LIKE 'http://127.0.0.1:%'
                       OR url LIKE 'https://127.0.0.1:%'
                       OR url LIKE 'http://localhost:%'
                       OR url LIKE 'https://localhost:%'
                       OR url LIKE 'http://[::1]:%'
                       OR url LIKE 'https://[::1]:%';
                    "#,
                )
                .context("failed backfilling live_views from web_tabs")?;
            }
            conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
            Self::record_audit(
                &conn,
                "MIGRATE",
                &format!("Migrated schema to v{SCHEMA_VERSION}"),
            );
        }
        Ok(())
    }
}
