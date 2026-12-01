//! Session lifecycle management: rename, archive/unarchive, delete, and formatted listing.
//!
//! Powers interactive `/rename [title]` and top-level `qioqio-harness sessions`.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, bail};

use crate::interactive::session_ops::{
    SessionMetadata, SessionSummary, read_session_metadata, write_session_metadata,
};

/// Updates the human-readable title in `<session_dir>/session.meta.json`.
pub fn rename_session(session_dir: &Path, raw_title: &str) -> Result<SessionMetadata> {
    let title = raw_title.trim();
    if title.is_empty() {
        bail!("session title cannot be empty");
    }
    let clean: String = title.chars().take(80).collect();
    let mut meta = read_session_metadata(session_dir);
    meta.title = Some(clean);
    write_session_metadata(session_dir, &meta)?;
    Ok(meta)
}

/// Marks a session as archived or unarchived in `<session_dir>/session.meta.json`.
pub fn set_session_archived(session_dir: &Path, archived: bool) -> Result<SessionMetadata> {
    if !session_dir.join("events.jsonl").is_file() {
        bail!(
            "'{}' is not a valid session directory (missing events.jsonl)",
            session_dir.display()
        );
    }
    let mut meta = read_session_metadata(session_dir);
    meta.archived = archived;
    write_session_metadata(session_dir, &meta)?;
    Ok(meta)
}

/// Permanently deletes a saved session directory after verifying it contains `events.jsonl`.
pub fn delete_session_dir(session_dir: &Path) -> Result<()> {
    if !session_dir.is_dir() || !session_dir.join("events.jsonl").is_file() {
        bail!(
            "refusing to delete '{}': not a valid session directory (missing events.jsonl)",
            session_dir.display()
        );
    }
    std::fs::remove_dir_all(session_dir)?;
    Ok(())
}

/// Formats discovered sessions into a compact scannable listing.
pub fn format_sessions_table(sessions: &[SessionSummary], include_archived: bool) -> String {
    let visible: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| include_archived || !s.archived)
        .collect();
    if visible.is_empty() {
        return if include_archived {
            "No saved sessions found.".to_owned()
        } else {
            "No active saved sessions found (use --all to include archived sessions).".to_owned()
        };
    }
    let mut out = format!("Saved sessions ({}):\n", visible.len());
    for s in visible {
        let title = s
            .title
            .as_deref()
            .map(|t| format!(" [{t}]"))
            .unwrap_or_default();
        let arch = if s.archived { " [archived]" } else { "" };
        let _ = writeln!(
            out,
            "  {}{}{}  |  {}  |  {} steps  |  \"{}\"",
            s.id, title, arch, s.timestamp, s.step_count, s.first_prompt
        );
    }
    out.trim_end().to_owned()
}

/// Serializes discovered sessions to JSON values for `--json`.
pub fn sessions_to_json(sessions: &[SessionSummary], include_archived: bool) -> serde_json::Value {
    let items: Vec<serde_json::Value> = sessions
        .iter()
        .filter(|s| include_archived || !s.archived)
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "title": s.title,
                "archived": s.archived,
                "dir": s.dir,
                "timestamp": s.timestamp,
                "step_count": s.step_count,
                "first_prompt": s.first_prompt,
            })
        })
        .collect();
    serde_json::json!({ "sessions": items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interactive::session_ops::discover_sessions;

    #[test]
    fn rename_archive_unarchive_and_delete_session_lifecycle() {
        let ws = std::env::temp_dir().join(format!("qioqio_sess_mgr_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        let sdir = ws.join(".qioqio/sessions/sess-alpha");
        std::fs::create_dir_all(&sdir).unwrap();
        std::fs::write(sdir.join("events.jsonl"), "").unwrap();

        let renamed = rename_session(&sdir, "Fix OAuth Race").expect("rename");
        assert_eq!(renamed.title.as_deref(), Some("Fix OAuth Race"));

        set_session_archived(&sdir, true).expect("archive");
        let dummy = ws.join(".qioqio/sessions/__cur__");
        let found = discover_sessions(&ws, &dummy);
        assert_eq!(found.len(), 1);
        assert!(found[0].archived);
        assert_eq!(found[0].title.as_deref(), Some("Fix OAuth Race"));
        assert!(format_sessions_table(&found, false).contains("No active saved sessions"));
        assert!(format_sessions_table(&found, true).contains("[Fix OAuth Race]"));

        set_session_archived(&sdir, false).expect("unarchive");
        let found2 = discover_sessions(&ws, &dummy);
        assert!(!found2[0].archived);
        assert!(format_sessions_table(&found2, false).contains("sess-alpha"));

        delete_session_dir(&sdir).expect("delete");
        assert!(!sdir.exists());

        let _ = std::fs::remove_dir_all(&ws);
    }
}
