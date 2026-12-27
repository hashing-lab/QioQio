//! SQLite persistence for thread-scoped embedded Web Viewer tabs (`web_tabs` table).

use anyhow::Result;
use chrono::Utc;
use rusqlite::{Connection, params};

use crate::domain::{WebLifecycleState, WebLoadStatus, WebTabState};

use super::DesktopDb;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WebTabRow {
    pub id: String,
    pub thread_id: String,
    pub position: usize,
    pub url: String,
    pub title: String,
    pub incognito: bool,
    pub zoom_factor: f64,
    pub last_snapshot_png: Option<Vec<u8>>,
    pub last_active_ms: i64,
    pub updated_at_ms: i64,
}

impl WebTabRow {
    pub(crate) fn into_dormant_state(self) -> WebTabState {
        let address_bar_draft = self.url.clone();
        WebTabState {
            id: self.id,
            thread_id: self.thread_id,
            position: self.position,
            url: self.url,
            address_bar_draft,
            title: self.title,
            lifecycle: WebLifecycleState::Dormant,
            load_status: WebLoadStatus::Idle,
            incognito: self.incognito,
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            zoom_factor: if self.zoom_factor.is_finite() && self.zoom_factor > 0.1 {
                self.zoom_factor
            } else {
                1.0
            },
            console_drawer_open: false,
            console_entries: Vec::new(),
            unread_error_count: 0,
            last_snapshot_png: self.last_snapshot_png,
            last_active_ms: self.last_active_ms,
            static_document: None,
            active_backend: None,
        }
    }
}

pub(crate) fn read_all_web_tab_rows(conn: &Connection) -> Result<Vec<WebTabRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, position, url, title, incognito, zoom_factor,
                last_snapshot_png, last_active_ms, updated_at_ms
         FROM web_tabs
         ORDER BY thread_id ASC, position ASC, last_active_ms ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        let pos_raw: i64 = row.get(2)?;
        Ok(WebTabRow {
            id: row.get(0)?,
            thread_id: row.get(1)?,
            position: pos_raw.max(0) as usize,
            url: row.get(3)?,
            title: row.get(4)?,
            incognito: row.get::<_, i32>(5)? != 0,
            zoom_factor: row.get(6)?,
            last_snapshot_png: row.get(7)?,
            last_active_ms: row.get(8)?,
            updated_at_ms: row.get(9)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

pub(crate) fn insert_web_tab_row(conn: &Connection, row: &WebTabRow) -> Result<()> {
    conn.execute(
        "INSERT INTO web_tabs (
            id, thread_id, position, url, title, incognito, zoom_factor,
            last_snapshot_png, last_active_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
            thread_id = excluded.thread_id,
            position = excluded.position,
            url = excluded.url,
            title = excluded.title,
            incognito = excluded.incognito,
            zoom_factor = excluded.zoom_factor,
            last_snapshot_png = excluded.last_snapshot_png,
            last_active_ms = excluded.last_active_ms,
            updated_at_ms = excluded.updated_at_ms",
        params![
            row.id,
            row.thread_id,
            row.position as i64,
            row.url,
            row.title,
            i32::from(row.incognito),
            row.zoom_factor,
            row.last_snapshot_png,
            row.last_active_ms,
            row.updated_at_ms,
        ],
    )?;
    Ok(())
}

impl DesktopDb {
    pub fn load_all_web_tabs(&self) -> Result<Vec<WebTabState>> {
        let conn = self.lock_conn()?;
        let rows = read_all_web_tab_rows(&conn)?;
        Ok(rows.into_iter().map(WebTabRow::into_dormant_state).collect())
    }

    pub fn upsert_web_tab(&self, tab: &WebTabState) -> Result<()> {
        let conn = self.lock_conn()?;
        let row = WebTabRow {
            id: tab.id.clone(),
            thread_id: tab.thread_id.clone(),
            position: tab.position,
            url: tab.url.clone(),
            title: tab.title.clone(),
            incognito: tab.incognito,
            zoom_factor: tab.zoom_factor,
            last_snapshot_png: tab.last_snapshot_png.clone(),
            last_active_ms: tab.last_active_ms,
            updated_at_ms: Utc::now().timestamp_millis(),
        };
        insert_web_tab_row(&conn, &row)?;
        Ok(())
    }

    pub fn delete_web_tab(&self, tab_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM web_tabs WHERE id = ?1", params![tab_id])?;
        Ok(())
    }

    pub fn delete_web_tabs_for_thread(&self, thread_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM web_tabs WHERE thread_id = ?1", params![thread_id])?;
        Ok(())
    }

    pub fn clear_all_web_tab_snapshots(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("UPDATE web_tabs SET last_snapshot_png = NULL", [])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{PresetId, build_preset_snapshot};

    #[test]
    fn schema_v21_persists_restores_dormant_and_cascades_on_thread_delete() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("web_tabs.sqlite");
        let snapshot = build_preset_snapshot(PresetId::IdleWorkspace);
        let thread_id = snapshot.threads[0].id.clone();

        {
            let db = DesktopDb::open_file(&db_path).unwrap();
            db.seed_snapshot(&snapshot).unwrap();
            let tab = WebTabState {
                id: "web-1".into(),
                thread_id: thread_id.clone(),
                position: 0,
                url: "https://example.com/docs".into(),
                address_bar_draft: "https://example.com/docs".into(),
                title: "Example Docs".into(),
                lifecycle: WebLifecycleState::Live,
                load_status: WebLoadStatus::Ready,
                incognito: true,
                can_go_back: true,
                can_go_forward: false,
                is_loading: false,
                zoom_factor: 1.25,
                console_drawer_open: true,
                console_entries: Vec::new(),
                unread_error_count: 3,
                last_snapshot_png: Some(vec![137, 80, 78, 71]),
                last_active_ms: 42_000,
                static_document: None,
                active_backend: None,
            };
            db.upsert_web_tab(&tab).unwrap();
            // Surviving threads retain web_tabs across seed_snapshot rebuilds.
            db.seed_snapshot(&snapshot).unwrap();
        }

        let db = DesktopDb::open_file(&db_path).unwrap();
        let loaded = db.load_all_web_tabs().unwrap();
        assert_eq!(loaded.len(), 1);
        let restored = &loaded[0];
        assert_eq!(restored.id, "web-1");
        assert_eq!(restored.thread_id, thread_id);
        assert_eq!(restored.url, "https://example.com/docs");
        assert_eq!(restored.title, "Example Docs");
        assert_eq!(restored.lifecycle, WebLifecycleState::Dormant);
        assert!(restored.incognito);
        assert!((restored.zoom_factor - 1.25).abs() < f64::EPSILON);
        assert_eq!(restored.last_snapshot_png.as_deref(), Some(&[137, 80, 78, 71][..]));

        db.delete_thread(&thread_id).unwrap();
        assert!(db.load_all_web_tabs().unwrap().is_empty());
    }
}
