use anyhow::Result;
use rusqlite::{OptionalExtension as _, params};

use super::DesktopDb;

impl DesktopDb {
    pub(crate) fn save_child_conversation_view(
        &self,
        parent: &str,
        turn: &str,
        call: &str,
        payload: &str,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO child_conversation_views (parent_id, turn_id, call_id, payload_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(parent_id, turn_id, call_id)
             DO UPDATE SET payload_json = excluded.payload_json",
            params![parent, turn, call, payload],
        )?;
        Ok(())
    }

    pub(crate) fn load_child_conversation_view(
        &self,
        parent: &str,
        turn: &str,
        call: &str,
    ) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        Ok(conn
            .query_row(
                "SELECT payload_json FROM child_conversation_views
                 WHERE parent_id = ?1 AND turn_id = ?2 AND call_id = ?3",
                params![parent, turn, call],
                |row| row.get(0),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{PresetId, build_preset_snapshot};

    #[test]
    fn child_view_survives_snapshot_rebuild_and_reopen_but_not_parent_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.sqlite");
        let snapshot = build_preset_snapshot(PresetId::IdleWorkspace);
        let parent = &snapshot.threads[0].id;
        let view = r#"{"session_id":"docs-1","status":"Completed","events":[]}"#;
        {
            let db = DesktopDb::open_file(&path).unwrap();
            db.seed_snapshot(&snapshot).unwrap();
            db.save_child_conversation_view(parent, "turn", "call", view)
                .unwrap();
            db.seed_snapshot(&snapshot).unwrap();
        }
        let db = DesktopDb::open_file(&path).unwrap();
        assert_eq!(
            db.load_child_conversation_view(parent, "turn", "call")
                .unwrap()
                .as_deref(),
            Some(view)
        );
        assert!(
            db.load_child_conversation_view(parent, "stale", "call")
                .unwrap()
                .is_none()
        );
        db.delete_thread(parent).unwrap();
        assert!(
            db.load_child_conversation_view(parent, "turn", "call")
                .unwrap()
                .is_none()
        );
        assert!(
            db.save_child_conversation_view(parent, "turn", "call", view)
                .is_err()
        );
    }
}
