//! Persistent storage for Room participant private DM & steer turns (`room_private_turns`).

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::params;

use crate::domain::{MemberPrivateTurn, ThreadId};

use super::DesktopDb;

pub(super) struct RoomPrivateTurnRow {
    pub thread_id: String,
    pub member_id: String,
    pub position: i64,
    pub payload_json: String,
}

pub(super) fn read_all_room_private_turn_rows(
    tx: &rusqlite::Transaction<'_>,
) -> Result<Vec<RoomPrivateTurnRow>> {
    let mut stmt = tx.prepare(
        "SELECT thread_id, member_id, position, payload_json
         FROM room_private_turns
         ORDER BY thread_id ASC, member_id ASC, position ASC",
    )?;
    let rows = stmt
        .query_map([], |row| {
            Ok(RoomPrivateTurnRow {
                thread_id: row.get(0)?,
                member_id: row.get(1)?,
                position: row.get(2)?,
                payload_json: row.get(3)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(super) fn insert_room_private_turn_row(
    tx: &rusqlite::Transaction<'_>,
    row: &RoomPrivateTurnRow,
) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO room_private_turns (thread_id, member_id, position, payload_json)
         VALUES (?1, ?2, ?3, ?4)",
        params![row.thread_id, row.member_id, row.position, row.payload_json],
    )?;
    Ok(())
}

impl DesktopDb {
    pub fn replace_room_private_turns(
        &self,
        thread_id: &str,
        member_id: &str,
        turns: &[MemberPrivateTurn],
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM room_private_turns WHERE thread_id = ?1 AND member_id = ?2",
            params![thread_id, member_id],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO room_private_turns (thread_id, member_id, position, payload_json)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (pos, turn) in turns.iter().enumerate() {
                stmt.execute(params![
                    thread_id,
                    member_id,
                    pos as i64,
                    serde_json::to_string(turn)?,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_room_private_turns_for_member(
        &self,
        thread_id: &str,
        member_id: &str,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM room_private_turns WHERE thread_id = ?1 AND member_id = ?2",
            params![thread_id, member_id],
        )?;
        Ok(())
    }

    pub fn delete_room_private_turns_for_thread(&self, thread_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM room_private_turns WHERE thread_id = ?1",
            params![thread_id],
        )?;
        Ok(())
    }

    pub fn load_all_room_private_turns(
        &self,
    ) -> Result<HashMap<(ThreadId, String), Vec<MemberPrivateTurn>>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT thread_id, member_id, payload_json
             FROM room_private_turns
             ORDER BY thread_id ASC, member_id ASC, position ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut out: HashMap<(ThreadId, String), Vec<MemberPrivateTurn>> = HashMap::new();
        for row in rows {
            let (tid, mid, payload) = row?;
            match serde_json::from_str::<MemberPrivateTurn>(&payload) {
                Ok(turn) => out.entry((tid, mid)).or_default().push(turn),
                Err(err) => {
                    tracing::warn!(%err, thread_id = %tid, member_id = %mid, "skipping unreadable persisted room private turn");
                }
            }
        }
        Ok(out)
    }
}
