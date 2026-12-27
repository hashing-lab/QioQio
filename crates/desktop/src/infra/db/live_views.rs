//! SQLite persistence for thread-scoped Live Views (`live_views` table).

use anyhow::Result;
use chrono::Utc;
use rusqlite::{Connection, params};

use crate::domain::{LiveViewEntry, LiveViewHealth, LiveViewSource};

use super::DesktopDb;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiveViewRow {
    pub id: String,
    pub thread_id: String,
    pub position: usize,
    pub title: String,
    pub subtitle: String,
    pub url: String,
    pub source: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

fn source_to_db(source: LiveViewSource) -> &'static str {
    match source {
        LiveViewSource::Agent => "agent",
        LiveViewSource::AutoDiscovered => "auto_discovered",
        LiveViewSource::User => "user",
    }
}

fn source_from_db(raw: &str) -> LiveViewSource {
    match raw.trim().to_ascii_lowercase().as_str() {
        "agent" => LiveViewSource::Agent,
        "user" => LiveViewSource::User,
        _ => LiveViewSource::AutoDiscovered,
    }
}

impl LiveViewRow {
    pub(crate) fn into_entry(self) -> LiveViewEntry {
        LiveViewEntry {
            id: self.id,
            thread_id: self.thread_id,
            title: self.title,
            subtitle: self.subtitle,
            url: self.url,
            source: source_from_db(&self.source),
            position: self.position,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            health: LiveViewHealth::Unknown,
            last_checked_ms: 0,
        }
    }
}

pub(crate) fn read_all_live_view_rows(conn: &Connection) -> Result<Vec<LiveViewRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, position, title, subtitle, url, source, created_at_ms, updated_at_ms
         FROM live_views
         ORDER BY thread_id ASC, position ASC, created_at_ms ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let pos_raw: i64 = row.get(2)?;
        Ok(LiveViewRow {
            id: row.get(0)?,
            thread_id: row.get(1)?,
            position: pos_raw.max(0) as usize,
            title: row.get(3)?,
            subtitle: row.get(4)?,
            url: row.get(5)?,
            source: row.get(6)?,
            created_at_ms: row.get(7)?,
            updated_at_ms: row.get(8)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

pub(crate) fn insert_live_view_row(conn: &Connection, row: &LiveViewRow) -> Result<()> {
    conn.execute(
        "INSERT INTO live_views (
            id, thread_id, position, title, subtitle, url, source, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(id) DO UPDATE SET
            thread_id = excluded.thread_id,
            position = excluded.position,
            title = excluded.title,
            subtitle = excluded.subtitle,
            url = excluded.url,
            source = excluded.source,
            updated_at_ms = excluded.updated_at_ms",
        params![
            row.id,
            row.thread_id,
            row.position as i64,
            row.title,
            row.subtitle,
            row.url,
            row.source,
            row.created_at_ms,
            row.updated_at_ms,
        ],
    )?;
    Ok(())
}

impl DesktopDb {
    pub fn load_all_live_views(&self) -> Result<Vec<LiveViewEntry>> {
        let conn = self.lock_conn()?;
        let rows = read_all_live_view_rows(&conn)?;
        Ok(rows.into_iter().map(LiveViewRow::into_entry).collect())
    }

    pub fn upsert_live_view(&self, entry: &LiveViewEntry) -> Result<()> {
        let conn = self.lock_conn()?;
        let row = LiveViewRow {
            id: entry.id.clone(),
            thread_id: entry.thread_id.clone(),
            position: entry.position,
            title: entry.title.clone(),
            subtitle: entry.subtitle.clone(),
            url: entry.url.clone(),
            source: source_to_db(entry.source).to_owned(),
            created_at_ms: entry.created_at_ms,
            updated_at_ms: if entry.updated_at_ms > 0 {
                entry.updated_at_ms
            } else {
                Utc::now().timestamp_millis()
            },
        };
        insert_live_view_row(&conn, &row)?;
        Ok(())
    }

    pub fn delete_live_view(&self, view_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM live_views WHERE id = ?1", params![view_id])?;
        Ok(())
    }

    pub fn delete_live_views_for_thread(&self, thread_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM live_views WHERE thread_id = ?1", params![thread_id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{PresetId, WebLifecycleState, WebLoadStatus, WebTabState, build_preset_snapshot};

    #[test]
    fn schema_v22_persists_live_views_survives_seed_and_cascades_on_delete() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("live_views.sqlite");
        let snapshot = build_preset_snapshot(PresetId::IdleWorkspace);
        let thread_id = snapshot.threads[0].id.clone();

        {
            let db = DesktopDb::open_file(&db_path).unwrap();
            db.seed_snapshot(&snapshot).unwrap();
            let entry = LiveViewEntry {
                id: "lv-1".into(),
                thread_id: thread_id.clone(),
                title: "Metrics Dashboard".into(),
                subtitle: "CPU & latency".into(),
                url: "http://127.0.0.1:8788/".into(),
                source: LiveViewSource::Agent,
                position: 0,
                created_at_ms: 1000,
                updated_at_ms: 2000,
                health: LiveViewHealth::Online,
                last_checked_ms: 2000,
            };
            db.upsert_live_view(&entry).unwrap();
            // Surviving threads retain live_views across seed_snapshot rebuilds.
            db.seed_snapshot(&snapshot).unwrap();
        }

        let db = DesktopDb::open_file(&db_path).unwrap();
        let loaded = db.load_all_live_views().unwrap();
        assert_eq!(loaded.len(), 1);
        let restored = &loaded[0];
        assert_eq!(restored.id, "lv-1");
        assert_eq!(restored.thread_id, thread_id);
        assert_eq!(restored.title, "Metrics Dashboard");
        assert_eq!(restored.subtitle, "CPU & latency");
        assert_eq!(restored.url, "http://127.0.0.1:8788/");
        assert_eq!(restored.source, LiveViewSource::Agent);
        assert_eq!(restored.health, LiveViewHealth::Unknown);

        db.delete_thread(&thread_id).unwrap();
        assert!(db.load_all_live_views().unwrap().is_empty());
    }

    #[test]
    fn schema_v22_backfills_existing_loopback_web_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("backfill.sqlite");
        let snapshot = build_preset_snapshot(PresetId::IdleWorkspace);
        let thread_id = snapshot.threads[0].id.clone();

        {
            let db = DesktopDb::open_file(&db_path).unwrap();
            db.seed_snapshot(&snapshot).unwrap();
            db.upsert_web_tab(&WebTabState {
                id: "wt-loop".into(),
                thread_id: thread_id.clone(),
                position: 0,
                url: "http://127.0.0.1:9090/".into(),
                address_bar_draft: "http://127.0.0.1:9090/".into(),
                title: "Local Dash".into(),
                lifecycle: WebLifecycleState::Dormant,
                load_status: WebLoadStatus::Idle,
                incognito: false,
                can_go_back: false,
                can_go_forward: false,
                is_loading: false,
                zoom_factor: 1.0,
                console_drawer_open: false,
                console_entries: Vec::new(),
                unread_error_count: 0,
                last_snapshot_png: None,
                last_active_ms: 55_000,
                static_document: None,
                active_backend: None,
            })
            .unwrap();
            db.upsert_web_tab(&WebTabState {
                id: "wt-ext".into(),
                thread_id: thread_id.clone(),
                position: 1,
                url: "https://example.com/".into(),
                address_bar_draft: "https://example.com/".into(),
                title: "External".into(),
                lifecycle: WebLifecycleState::Dormant,
                load_status: WebLoadStatus::Idle,
                incognito: false,
                can_go_back: false,
                can_go_forward: false,
                is_loading: false,
                zoom_factor: 1.0,
                console_drawer_open: false,
                console_entries: Vec::new(),
                unread_error_count: 0,
                last_snapshot_png: None,
                last_active_ms: 56_000,
                static_document: None,
                active_backend: None,
            })
            .unwrap();
            // Simulate upgrading from schema v21 with no live_views rows yet.
            let conn = db.lock_conn().unwrap();
            conn.execute_batch("DROP TABLE live_views; PRAGMA user_version = 21;")
                .unwrap();
        }

        let db = DesktopDb::open_file(&db_path).unwrap();
        let loaded = db.load_all_live_views().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "lv-wt-loop");
        assert_eq!(loaded[0].title, "Local Dash");
        assert_eq!(loaded[0].url, "http://127.0.0.1:9090/");
        assert_eq!(loaded[0].source, LiveViewSource::AutoDiscovered);
    }
}
