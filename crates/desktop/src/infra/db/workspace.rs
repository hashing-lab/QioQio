//! Workspace snapshots, projects, threads and atomic timeline persistence.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use rusqlite::params;

use crate::domain::{
    DiffFile, Project, ReasoningEffort, RoomConfig, SessionStatus, Thread, ThreadId,
    ThreadTitleSource, TimelineItem, WorkMode, WorkspaceSnapshot, WorkspaceStrategy,
};
use crate::infra::service::AgentBackend;

use super::DesktopDb;

fn encode_room_config(room_config: Option<&RoomConfig>) -> Result<String> {
    match room_config {
        Some(cfg) => Ok(serde_json::to_string(cfg)?),
        None => Ok(String::new()),
    }
}

fn decode_room_config(conn: &rusqlite::Connection, thread_id: &str, raw: &str) -> Option<RoomConfig> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match serde_json::from_str::<RoomConfig>(trimmed) {
        Ok(cfg) => Some(cfg),
        Err(err) => {
            tracing::error!(
                thread_id,
                %err,
                "failed deserializing persisted room_config_json; refusing silent discard without audit"
            );
            DesktopDb::record_audit(
                conn,
                "DECODE_ROOM_CONFIG_ERR",
                &format!("{thread_id}: {err}"),
            );
            None
        }
    }
}

impl DesktopDb {
    pub fn seed_snapshot(&self, snapshot: &WorkspaceSnapshot) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let surviving_web_tabs = super::web_tabs::read_all_web_tab_rows(&tx)?;
        let surviving_live_views = super::live_views::read_all_live_view_rows(&tx)?;
        let surviving_thread_tasks = super::planning_records::read_all_thread_task_rows(&tx)?;
        let surviving_thread_milestones =
            super::planning_records::read_all_thread_milestone_rows(&tx)?;
        let surviving_room_private_turns =
            super::room_private_turns::read_all_room_private_turn_rows(&tx)?;

        tx.execute("DELETE FROM diff_files", [])?;
        tx.execute("DELETE FROM timeline_items", [])?;
        tx.execute("DELETE FROM threads", [])?;
        tx.execute("DELETE FROM projects", [])?;

        for (idx, proj) in snapshot.projects.iter().enumerate() {
            tx.execute(
                "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order, module_overrides_json, module_option_overrides_json, remote_host_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    proj.id,
                    proj.name,
                    proj.root_path,
                    proj.default_branch,
                    proj.git_remote,
                    i32::from(proj.collapsed),
                    idx as i64,
                    serde_json::to_string(&proj.module_overrides)?,
                    serde_json::to_string(&proj.module_option_overrides)?,
                    proj.remote_host_id,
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
                    module_overrides_json, module_option_overrides_json, scenario_id,
                    room_config_json, title_source, synced_event_head_id, resume_pending
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33)",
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
                    serde_json::to_string(&thread.module_option_overrides)?,
                    thread.scenario_id,
                    encode_room_config(thread.room_config.as_ref())?,
                    thread.title_source.as_db_str(),
                    thread.synced_event_head_id,
                    i32::from(thread.resume_pending),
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

        // Snapshot rebuild temporarily deletes and recreates surviving parents.
        // Remove projections only for parents that are actually absent afterwards.
        tx.execute(
            "DELETE FROM child_conversation_views AS child
             WHERE NOT EXISTS (SELECT 1 FROM threads WHERE id = child.parent_id)",
            [],
        )?;
        for row in surviving_web_tabs {
            if snapshot.threads.iter().any(|t| t.id == row.thread_id) {
                super::web_tabs::insert_web_tab_row(&tx, &row)?;
            }
        }
        for row in surviving_live_views {
            if snapshot.threads.iter().any(|t| t.id == row.thread_id) {
                super::live_views::insert_live_view_row(&tx, &row)?;
            }
        }
        for row in surviving_thread_tasks {
            if snapshot.threads.iter().any(|t| t.id == row.thread_id) {
                super::planning_records::insert_thread_task_row(&tx, &row)?;
            }
        }
        for row in surviving_thread_milestones {
            if snapshot.threads.iter().any(|t| t.id == row.thread_id) {
                super::planning_records::insert_thread_milestone_row(&tx, &row)?;
            }
        }
        for row in surviving_room_private_turns {
            if snapshot.threads.iter().any(|t| t.id == row.thread_id) {
                super::room_private_turns::insert_room_private_turn_row(&tx, &row)?;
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
            "SELECT id, name, root_path, default_branch, git_remote, collapsed, module_overrides_json, module_option_overrides_json, remote_host_id
             FROM projects ORDER BY sort_order ASC",
        )?;
        let projects: Vec<Project> = proj_stmt
            .query_map([], |row| {
                let raw_mods: String = row.get(6)?;
                let parsed_mods =
                    serde_json::from_str::<BTreeMap<String, bool>>(&raw_mods).unwrap_or_default();
                let raw_opts: String = row.get(7)?;
                let parsed_opts =
                    serde_json::from_str::<BTreeMap<String, bool>>(&raw_opts).unwrap_or_default();
                Ok(Project {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    root_path: row.get(2)?,
                    default_branch: row.get(3)?,
                    git_remote: row.get(4)?,
                    collapsed: row.get::<_, i32>(5)? != 0,
                    module_overrides: crate::domain::sanitize_module_overrides(&parsed_mods),
                    module_option_overrides: crate::domain::sanitize_module_option_overrides(
                        &parsed_opts,
                    ),
                    remote_host_id: row.get(8)?,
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
                    module_overrides_json, module_option_overrides_json, scenario_id,
                    room_config_json, title_source, synced_event_head_id, resume_pending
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
                    row.get::<_, String>(26)?,
                    row.get::<_, Option<String>>(27)?,
                    row.get::<_, String>(28)?,
                    row.get::<_, String>(29)?,
                    row.get::<_, Option<String>>(30)?,
                    row.get::<_, i32>(31)? != 0,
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
                    module_option_overrides_json,
                    scenario_id_raw,
                    room_config_json,
                    title_source_raw,
                    synced_event_head_id,
                    resume_pending,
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
            let parsed_opts =
                serde_json::from_str::<BTreeMap<String, bool>>(&module_option_overrides_json)
                    .unwrap_or_default();
            let scenario_id = scenario_id_raw
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(crate::domain::normalize_desktop_scenario_id);
            let created_at_ms = if created_at_ms_raw > 0 {
                created_at_ms_raw
            } else {
                last_activity_ms
            };
            let room_config = decode_room_config(&conn, &id, &room_config_json);
            threads.push(Thread {
                id,
                project_id,
                title,
                title_source: ThreadTitleSource::from_db_str(&title_source_raw),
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
                module_option_overrides: crate::domain::sanitize_module_option_overrides(
                    &parsed_opts,
                ),
                scenario_id,
                room_config,
                synced_event_head_id,
                resume_pending,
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
            "INSERT INTO projects (id, name, root_path, default_branch, git_remote, collapsed, sort_order, module_overrides_json, module_option_overrides_json, remote_host_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, COALESCE((SELECT MAX(sort_order) + 1 FROM projects), 0), ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                root_path = excluded.root_path,
                default_branch = excluded.default_branch,
                git_remote = excluded.git_remote,
                collapsed = excluded.collapsed,
                module_overrides_json = excluded.module_overrides_json,
                module_option_overrides_json = excluded.module_option_overrides_json,
                remote_host_id = excluded.remote_host_id",
            params![
                project.id,
                project.name,
                project.root_path,
                project.default_branch,
                project.git_remote,
                i32::from(project.collapsed),
                serde_json::to_string(&project.module_overrides)?,
                serde_json::to_string(&project.module_option_overrides)?,
                project.remote_host_id,
            ],
        )?;
        Self::record_audit(&conn, "UPSERT_PROJECT", &project.id);
        Ok(())
    }

    pub fn delete_project(&self, project_id: &str) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM child_conversation_views WHERE parent_id IN (SELECT id FROM threads WHERE project_id = ?1)",
            params![project_id],
        )?;
        tx.execute("DELETE FROM projects WHERE id = ?1", params![project_id])?;
        tx.commit()?;
        Self::record_audit(&conn, "DELETE_PROJECT", project_id);
        Ok(())
    }

    fn upsert_thread_on_conn(conn: &rusqlite::Connection, thread: &Thread) -> Result<()> {
        let mut stmt = conn.prepare(
            "INSERT INTO threads (
                id, project_id, title, pinned, status_json, work_mode_json,
                workspace_strategy_json, model_id, reasoning_effort_json,
                context_used_tokens, context_limit_tokens, diff_added, diff_removed,
                updated_at, unread, sort_order, agent_backend_json, last_activity_ms, pinned_at_ms,
                last_input_tokens, last_turn_input_tokens, active_context_tokens_est,
                pending_compaction_request_id, created_at_ms, archived, archived_at_ms,
                module_overrides_json, module_option_overrides_json, scenario_id, room_config_json, title_source, synced_event_head_id, resume_pending
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32)
             ON CONFLICT(id) DO UPDATE SET
                project_id = excluded.project_id,
                title = excluded.title,
                title_source = excluded.title_source,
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
                module_overrides_json = excluded.module_overrides_json,
                module_option_overrides_json = excluded.module_option_overrides_json,
                scenario_id = excluded.scenario_id,
                room_config_json = excluded.room_config_json,
                synced_event_head_id = excluded.synced_event_head_id,
                resume_pending = excluded.resume_pending",
        )?;
        stmt.execute(params![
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
            serde_json::to_string(&thread.module_option_overrides)?,
            thread.scenario_id,
            encode_room_config(thread.room_config.as_ref())?,
            thread.title_source.as_db_str(),
            thread.synced_event_head_id,
            i32::from(thread.resume_pending),
        ])?;
        Ok(())
    }

    fn upsert_timeline_rows_on_tx<'a>(
        tx: &rusqlite::Transaction<'_>,
        thread_id: &str,
        updates: impl IntoIterator<Item = (usize, &'a TimelineItem)>,
    ) -> Result<()> {
        let mut stmt = tx.prepare(
            "INSERT OR REPLACE INTO timeline_items (id, thread_id, position, payload_json)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (pos, item) in updates {
            stmt.execute(params![
                format!("{thread_id}::{}", item.id()),
                thread_id,
                pos as i64,
                serde_json::to_string(item)?,
            ])?;
        }
        Ok(())
    }

    pub fn upsert_thread(&self, thread: &Thread) -> Result<()> {
        let conn = self.lock_conn()?;
        Self::upsert_thread_on_conn(&conn, thread)?;
        Self::record_audit(&conn, "UPSERT_THREAD", &thread.id);
        Ok(())
    }

    pub fn delete_thread(&self, thread_id: &str) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM child_conversation_views WHERE parent_id = ?1",
            params![thread_id],
        )?;
        tx.execute("DELETE FROM threads WHERE id = ?1", params![thread_id])?;
        tx.commit()?;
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
        Self::upsert_timeline_rows_on_tx(&tx, thread_id, items.iter().enumerate())?;
        tx.commit()?;
        Self::record_audit(&conn, "SYNC_TIMELINE", thread_id);
        Ok(())
    }

    fn sync_timeline_rows_incremental_on_tx(
        tx: &rusqlite::Transaction<'_>,
        thread_id: &str,
        items: &[TimelineItem],
        dirty_indices: &[usize],
    ) -> Result<()> {
        let existing_ids: Vec<(String, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT id, position FROM timeline_items WHERE thread_id = ?1 ORDER BY position ASC",
            )?;
            let rows = stmt.query_map(params![thread_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };

        let prefix_matches = existing_ids.len() <= items.len()
            && existing_ids.iter().enumerate().all(|(pos, (db_id, db_pos))| {
                let item_id = items[pos].id();
                *db_pos == pos as i64
                    && db_id.len() == thread_id.len() + 2 + item_id.len()
                    && db_id.starts_with(thread_id)
                    && db_id.as_bytes().get(thread_id.len()..thread_id.len() + 2) == Some(b"::")
                    && db_id.ends_with(item_id)
            });

        if prefix_matches {
            let mut indices: Vec<usize> = dirty_indices
                .iter()
                .copied()
                .filter(|&idx| idx < items.len())
                .collect();
            indices.extend(existing_ids.len()..items.len());
            indices.sort_unstable();
            indices.dedup();
            if !indices.is_empty() {
                Self::upsert_timeline_rows_on_tx(
                    tx,
                    thread_id,
                    indices.into_iter().map(|pos| (pos, &items[pos])),
                )?;
            }
            return Ok(());
        }

        tx.execute(
            "DELETE FROM timeline_items WHERE thread_id = ?1",
            params![thread_id],
        )?;
        Self::upsert_timeline_rows_on_tx(tx, thread_id, items.iter().enumerate())
    }

    /// Incrementally syncs only the mutated or newly appended timeline rows inside a single
    /// SQLite transaction when the existing persisted prefix matches `items`, falling back
    /// atomically to a full replacement if rows were removed, reordered, or not yet seeded.
    pub fn sync_thread_timeline_dirty(
        &self,
        thread_id: &str,
        items: &[TimelineItem],
        dirty_indices: &[usize],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        Self::sync_timeline_rows_incremental_on_tx(&tx, thread_id, items, dirty_indices)?;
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
        Self::upsert_thread_on_conn(&tx, thread)?;
        tx.execute(
            "DELETE FROM timeline_items WHERE thread_id = ?1",
            params![thread.id],
        )?;
        Self::upsert_timeline_rows_on_tx(&tx, &thread.id, items.iter().enumerate())?;
        tx.commit()?;
        Self::record_audit(&conn, "COMMIT_THREAD_TIMELINE", &thread.id);
        Ok(())
    }

    /// Atomically persists a thread metadata update alongside only the newly appended or mutated
    /// timeline rows inside one SQLite transaction when the existing prefix matches, falling back
    /// cleanly to a full timeline rewrite whenever rows were removed, compacted, or reordered.
    pub fn commit_thread_and_sync_timeline_dirty(
        &self,
        thread: &Thread,
        items: &[TimelineItem],
        dirty_indices: &[usize],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        Self::upsert_thread_on_conn(&tx, thread)?;
        Self::sync_timeline_rows_incremental_on_tx(&tx, &thread.id, items, dirty_indices)?;
        tx.commit()?;
        Self::record_audit(&conn, "COMMIT_THREAD_TIMELINE", &thread.id);
        Ok(())
    }

    /// Best-effort passive WAL checkpoint invoked on graceful shutdown / signal termination
    /// so committed in-flight streaming frames are consolidated cleanly before exit.
    pub fn checkpoint_wal_passive(&self) {
        if let Ok(conn) = self.lock_conn() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        }
    }

    pub async fn seed_snapshot_async(&self, snapshot: WorkspaceSnapshot) -> Result<()> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.seed_snapshot(&snapshot))
            .await
            .context("tokio spawn_blocking panicked")?
    }
}
