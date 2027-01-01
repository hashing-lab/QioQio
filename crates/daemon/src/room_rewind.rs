//! Shared Single Source of Truth (SSOT) rollback resolution and offline rewind helpers
//! used by both `qioqio-cli` (`room_host`) and `qioqio-desktop`.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;

use chrono::{DateTime, Utc};
use qioqio_core::{
    EventEnvelope, EventId, EventLog, EventPayload, JsonlTreeEventLog, SessionOwnerInfo,
    USER_INPUT_CLIENT_MSG_ID_KEY, USER_INPUT_ROOM_FEED_SEQ_KEY,
};

use crate::local_session::{RoomFeedEntry, RoomFeedKind};

/// Computed rollback instruction for a single member's `events.jsonl` lineage during a room rewind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemberRollbackPlan {
    /// Member has no events at or after `target_seq`; leave its log and runtime untouched.
    Unchanged,
    /// Move member's `.head` to the specified event (`None` resets to an empty conversation).
    RollbackTo(Option<EventId>),
}

/// Normalizes prompt text for legacy fallback matching when older logs lack explicit anchor IDs.
fn normalize_prompt_for_match(raw: &str) -> String {
    let base = raw
        .split("\n\n[Attached Workspace Files]")
        .next()
        .unwrap_or(raw);
    base.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn prompts_match_legacy(ui_prompt: &str, logged_prompt: &str) -> bool {
    let a = normalize_prompt_for_match(ui_prompt);
    let b = normalize_prompt_for_match(logged_prompt);
    if a.is_empty() || b.is_empty() {
        return a == b;
    }
    a == b || b.ends_with(&a) || a.ends_with(&b)
}

/// Resolves the target `.head` event for undoing a single-session user message (`msg_id`).
///
/// - Returns `Some(target_head)` (`Some(Some(parent))` or `Some(None)` before Turn 1) when the
///   target `UserInput` is found in `lineage`.
/// - Returns `None` when the target message was never persisted to `events.jsonl` (so `.head`
///   does not need to move).
#[must_use]
pub fn resolve_single_session_rollback_head(
    lineage: &[EventEnvelope],
    client_msg_id: &str,
    user_ordinal: usize,
    prompt_text: &str,
) -> Option<Option<EventId>> {
    // 1. Exact typed anchor match (`metadata["client_msg_id"] == client_msg_id`).
    if !client_msg_id.trim().is_empty()
        && let Some(ev) = lineage.iter().find(|ev| {
            matches!(
                &ev.payload,
                EventPayload::UserInput { metadata, .. }
                    if metadata
                        .get(USER_INPUT_CLIENT_MSG_ID_KEY)
                        .and_then(serde_json::Value::as_str)
                        == Some(client_msg_id)
            )
        })
    {
        return Some(ev.parent_id.clone());
    }

    // 2. Legacy fallback for sessions written before `client_msg_id` anchoring:
    //    collect non-empty real UserInput records along the active lineage.
    let user_events: Vec<&EventEnvelope> = lineage
        .iter()
        .filter(|ev| match &ev.payload {
            EventPayload::UserInput { content, .. } => !content.trim().is_empty(),
            _ => false,
        })
        .collect();
    if user_events.is_empty() {
        return None;
    }

    // Check ordinal position first when prompt matches (handles repeated identical prompts cleanly).
    if let Some(ev) = user_events.get(user_ordinal)
        && let EventPayload::UserInput { content, .. } = &ev.payload
        && prompts_match_legacy(prompt_text, content)
    {
        return Some(ev.parent_id.clone());
    }

    // If in-place retries inserted extra UserInput events before this bubble, scan from
    // `user_ordinal` onward for the earliest prompt match.
    if !prompt_text.trim().is_empty()
        && let Some(ev) = user_events
            .iter()
            .skip(user_ordinal)
            .find(|ev| match &ev.payload {
                EventPayload::UserInput { content, .. } => {
                    prompts_match_legacy(prompt_text, content)
                }
                _ => false,
            })
    {
        return Some(ev.parent_id.clone());
    }

    // Final positional fallback if attachments/expansions altered the logged prompt text.
    user_events.get(user_ordinal).map(|ev| ev.parent_id.clone())
}

/// Computes how a room member's active `events.jsonl` lineage must roll back when the room
/// rewinds to before `target_seq` (keeping only public feed entries with `seq < target_seq`).
#[must_use]
pub fn compute_member_rollback_plan(
    lineage: &[EventEnvelope],
    target_seq: u64,
    target_timestamp: Option<DateTime<Utc>>,
) -> MemberRollbackPlan {
    if lineage.is_empty() {
        return MemberRollbackPlan::Unchanged;
    }
    if target_seq <= 1 {
        return MemberRollbackPlan::RollbackTo(None);
    }

    let mut saw_any_seq_anchor = false;
    for ev in lineage {
        match &ev.payload {
            EventPayload::UserInput { metadata, .. } => {
                if let Some(seq) = metadata
                    .get(USER_INPUT_ROOM_FEED_SEQ_KEY)
                    .and_then(serde_json::Value::as_u64)
                {
                    saw_any_seq_anchor = true;
                    if seq >= target_seq {
                        return MemberRollbackPlan::RollbackTo(ev.parent_id.clone());
                    }
                } else if let Some(ts) = target_timestamp
                    && ev.timestamp >= ts
                {
                    // Un-anchored user inputs (e.g. legacy turns or follow-up steers) fall back
                    // to the target feed entry's timestamp so steered turns are never orphaned.
                    return MemberRollbackPlan::RollbackTo(ev.parent_id.clone());
                }
            }
            EventPayload::SteeringInject { .. } | EventPayload::CompactionCheckpoint { .. } => {
                if let Some(ts) = target_timestamp
                    && ev.timestamp >= ts
                {
                    return MemberRollbackPlan::RollbackTo(ev.parent_id.clone());
                }
            }
            EventPayload::ExternalAgentOutput { .. } => {
                if !saw_any_seq_anchor
                    && let Some(ts) = target_timestamp
                    && ev.timestamp >= ts
                {
                    return MemberRollbackPlan::RollbackTo(ev.parent_id.clone());
                }
            }
            _ => {}
        }
    }

    MemberRollbackPlan::Unchanged
}

/// Reads all valid entries from `<session_dir>/room_feed.jsonl`.
#[must_use]
pub fn read_room_feed_entries(feed_path: &Path) -> Vec<RoomFeedEntry> {
    let Ok(file) = fs::File::open(feed_path) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<RoomFeedEntry>(trimmed) {
            entries.push(entry);
        }
    }
    entries
}

/// Resolves the `room_feed.jsonl` `seq` corresponding to a Room `UserMessage` bubble.
#[must_use]
pub fn resolve_room_feed_target_seq(
    feed_path: &Path,
    stored_seq: Option<u64>,
    request_id: Option<&str>,
    user_ordinal: usize,
    prompt_text: &str,
) -> Option<u64> {
    if let Some(seq) = stored_seq.filter(|&s| s > 0) {
        return Some(seq);
    }
    let entries = read_room_feed_entries(feed_path);
    if entries.is_empty() {
        return None;
    }

    if let Some(rid) = request_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(found) = entries
            .iter()
            .find(|e| e.kind == RoomFeedKind::User && e.request_id.as_deref() == Some(rid))
    {
        return Some(found.seq);
    }

    let user_entries: Vec<&RoomFeedEntry> = entries
        .iter()
        .filter(|e| e.kind == RoomFeedKind::User)
        .collect();
    if let Some(entry) = user_entries.get(user_ordinal)
        && prompts_match_legacy(prompt_text, &entry.text)
    {
        return Some(entry.seq);
    }
    if !prompt_text.trim().is_empty()
        && let Some(entry) = user_entries
            .iter()
            .skip(user_ordinal)
            .find(|e| prompts_match_legacy(prompt_text, &e.text))
    {
        return Some(entry.seq);
    }
    user_entries.get(user_ordinal).map(|e| e.seq)
}

/// Atomically rewrites `feed_path` keeping only entries with `seq < target_seq`.
/// Returns `(new_latest_seq, target_timestamp)` where `target_timestamp` is the parsed timestamp
/// of the first removed entry (for legacy member log fallback).
pub fn truncate_room_feed_file(
    feed_path: &Path,
    target_seq: u64,
) -> Result<(u64, Option<DateTime<Utc>>), String> {
    let entries = read_room_feed_entries(feed_path);
    let target_ts = entries
        .iter()
        .find(|e| e.seq >= target_seq)
        .and_then(|e| DateTime::parse_from_rfc3339(&e.timestamp).ok())
        .map(|dt| dt.with_timezone(&Utc));
    let kept: Vec<RoomFeedEntry> = entries
        .into_iter()
        .filter(|e| e.seq < target_seq)
        .collect();
    let new_latest_seq = kept.last().map_or(0, |e| e.seq);

    if let Some(parent) = feed_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create room feed dir '{}': {e}", parent.display()))?;
    }
    let tmp_path = feed_path.with_extension(format!("jsonl.tmp.{}", std::process::id()));
    let write_res: Result<(), String> = (|| {
        let mut tmp = fs::File::create(&tmp_path)
            .map_err(|e| format!("create temp room feed '{}': {e}", tmp_path.display()))?;
        for entry in &kept {
            serde_json::to_writer(&mut tmp, entry)
                .map_err(|e| format!("serialize room feed entry: {e}"))?;
            tmp.write_all(b"\n")
                .map_err(|e| format!("write temp room feed newline: {e}"))?;
        }
        tmp.sync_all()
            .map_err(|e| format!("fsync temp room feed: {e}"))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, feed_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("atomic replace '{}': {err}", feed_path.display()));
    }
    Ok((new_latest_seq, target_ts))
}

/// Offline room rewind used when no live Room Host process is running for `session_dir`:
/// acquires exclusive locks on all member logs first (fail-closed before mutating any file),
/// then atomically truncates `room_feed.jsonl` and rewinds every affected member's `.head`.
pub async fn rewind_room_session_offline(
    session_dir: &Path,
    target_seq: u64,
) -> Result<(u64, Vec<String>), String> {
    let feed_path = session_dir.join("room_feed.jsonl");
    let target_ts = if feed_path.is_file() {
        read_room_feed_entries(&feed_path)
            .into_iter()
            .find(|e| e.seq >= target_seq)
            .and_then(|e| DateTime::parse_from_rfc3339(&e.timestamp).ok())
            .map(|dt| dt.with_timezone(&Utc))
    } else {
        None
    };

    // Phase 1: acquire all member exclusive locks and compute plans BEFORE truncating room_feed.jsonl
    // so an ownership conflict on any active member fails closed with zero split-brain mutation.
    let mut locked_members: Vec<(String, std::path::PathBuf, JsonlTreeEventLog, MemberRollbackPlan)> =
        Vec::new();
    let members_dir = session_dir.join("members");
    if members_dir.is_dir() {
        let entries = fs::read_dir(&members_dir)
            .map_err(|e| format!("read members dir '{}': {e}", members_dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let log_path = path.join("events.jsonl");
            if !log_path.is_file() {
                continue;
            }
            let log = JsonlTreeEventLog::open_exclusive(
                &log_path,
                SessionOwnerInfo::current("desktop-room-rewind", None),
            )
            .map_err(|e| format!("lock member log '{}': {e}", log_path.display()))?;
            let lineage = match log
                .head()
                .await
                .map_err(|e| format!("read member head '{}': {e}", log_path.display()))?
            {
                Some(hid) => log
                    .lineage(&hid)
                    .await
                    .map_err(|e| format!("read member lineage '{}': {e}", log_path.display()))?,
                None => Vec::new(),
            };
            let plan = compute_member_rollback_plan(&lineage, target_seq, target_ts);
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_owned();
            locked_members.push((name, log_path, log, plan));
        }
    }

    // Phase 2: atomically truncate room_feed.jsonl and commit member head updates while all locks are held.
    let new_latest_seq = if feed_path.is_file() {
        truncate_room_feed_file(&feed_path, target_seq)?.0
    } else {
        0
    };

    let mut rewound_members = Vec::new();
    for (name, log_path, log, plan) in locked_members {
        if let MemberRollbackPlan::RollbackTo(target_head) = plan {
            log.set_head(target_head)
                .await
                .map_err(|e| format!("set member head '{}': {e}", log_path.display()))?;
            if !name.is_empty() {
                rewound_members.push(name);
            }
        }
    }

    Ok((new_latest_seq, rewound_members))
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{AgentId, ExecutorKind, FinishReason, TokenUsage};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn make_user_ev(
        parent: Option<&EventId>,
        content: &str,
        client_msg_id: Option<&str>,
        room_seq: Option<u64>,
    ) -> EventEnvelope {
        let mut metadata = BTreeMap::new();
        if let Some(mid) = client_msg_id {
            metadata.insert(USER_INPUT_CLIENT_MSG_ID_KEY.to_owned(), json!(mid));
        }
        if let Some(seq) = room_seq {
            metadata.insert(USER_INPUT_ROOM_FEED_SEQ_KEY.to_owned(), json!(seq));
        }
        EventEnvelope::new(
            parent.cloned(),
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: content.to_owned(),
                metadata,
            },
        )
    }

    fn make_reply_ev(parent: Option<&EventId>, content: &str) -> EventEnvelope {
        EventEnvelope::new(
            parent.cloned(),
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "test".to_owned(),
                content: content.to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            },
        )
    }

    #[test]
    fn single_session_rollback_uses_client_msg_id_and_handles_turn_one() {
        let u1 = make_user_ev(None, "first prompt", Some("u-1"), None);
        let a1 = make_reply_ev(Some(&u1.id), "first reply");
        let u2 = make_user_ev(Some(&a1.id), "second prompt", Some("u-2"), None);
        let a2 = make_reply_ev(Some(&u2.id), "second reply");
        let lineage = vec![u1.clone(), a1.clone(), u2.clone(), a2];

        // Roll back to before u-2 -> head becomes a1.id
        assert_eq!(
            resolve_single_session_rollback_head(&lineage, "u-2", 1, "second prompt"),
            Some(Some(a1.id.clone()))
        );
        // Roll back to before u-1 -> head becomes None (empty session)
        assert_eq!(
            resolve_single_session_rollback_head(&lineage, "u-1", 0, "first prompt"),
            Some(None)
        );
        // Unpersisted third prompt -> None (no head move required)
        assert_eq!(
            resolve_single_session_rollback_head(&lineage, "u-3", 2, "never persisted"),
            None
        );
    }

    #[test]
    fn single_session_rollback_legacy_fallback_handles_retries() {
        let u1_fail = make_user_ev(None, "first prompt", None, None);
        let u1_retry = make_user_ev(Some(&u1_fail.id), "first prompt", None, None);
        let a1 = make_reply_ev(Some(&u1_retry.id), "ok");
        let u2 = make_user_ev(Some(&a1.id), "second prompt", None, None);
        let lineage = vec![u1_fail, u1_retry, a1.clone(), u2];

        // Bubble 0 rolls back before the first attempt -> None
        assert_eq!(
            resolve_single_session_rollback_head(&lineage, "u-legacy-0", 0, "first prompt"),
            Some(None)
        );
        // Bubble 1 matches "second prompt" despite the extra retry UserInput before it
        assert_eq!(
            resolve_single_session_rollback_head(&lineage, "u-legacy-1", 1, "second prompt"),
            Some(Some(a1.id))
        );
    }

    #[test]
    fn member_rollback_plan_uses_room_feed_seq_clock() {
        let u1 = make_user_ev(None, "turn A", None, Some(1));
        let a1 = make_reply_ev(Some(&u1.id), "reply A");
        let u2 = make_user_ev(Some(&a1.id), "turn B", None, Some(4));
        let a2 = make_reply_ev(Some(&u2.id), "reply B");
        let lineage = vec![u1, a1.clone(), u2, a2];

        // Rewind before seq=5 -> member untouched
        assert_eq!(
            compute_member_rollback_plan(&lineage, 5, None),
            MemberRollbackPlan::Unchanged
        );
        // Rewind before seq=4 -> rollback to a1
        assert_eq!(
            compute_member_rollback_plan(&lineage, 4, None),
            MemberRollbackPlan::RollbackTo(Some(a1.id.clone()))
        );
        // Rewind before seq=3 -> still rolls back seq=4 to a1
        assert_eq!(
            compute_member_rollback_plan(&lineage, 3, None),
            MemberRollbackPlan::RollbackTo(Some(a1.id))
        );
        // Rewind before seq=1 -> empty session
        assert_eq!(
            compute_member_rollback_plan(&lineage, 1, None),
            MemberRollbackPlan::RollbackTo(None)
        );
    }

    #[tokio::test]
    async fn offline_room_rewind_truncates_feed_and_rewinds_only_affected_members() {
        let dir = tempfile::tempdir().unwrap();
        let feed_path = dir.path().join("room_feed.jsonl");
        let entries = vec![
            RoomFeedEntry {
                seq: 1,
                kind: RoomFeedKind::User,
                member_id: None,
                handle: None,
                target_handles: vec!["a".into()],
                text: "msg 1".into(),
                timestamp: Utc::now().to_rfc3339(),
                task_worktree: None,
                request_id: Some("req-1".into()),
            },
            RoomFeedEntry {
                seq: 2,
                kind: RoomFeedKind::MemberReply,
                member_id: Some("m-a".into()),
                handle: Some("a".into()),
                target_handles: Vec::new(),
                text: "reply 1".into(),
                timestamp: Utc::now().to_rfc3339(),
                task_worktree: None,
                request_id: None,
            },
            RoomFeedEntry {
                seq: 3,
                kind: RoomFeedKind::User,
                member_id: None,
                handle: None,
                target_handles: vec!["b".into()],
                text: "msg 2".into(),
                timestamp: Utc::now().to_rfc3339(),
                task_worktree: None,
                request_id: Some("req-2".into()),
            },
        ];
        {
            let mut f = fs::File::create(&feed_path).unwrap();
            for e in &entries {
                serde_json::to_writer(&mut f, e).unwrap();
                writeln!(f).unwrap();
            }
        }

        // Member A only spoke at seq=1; Member B spoke at seq=3
        let m_a_dir = dir.path().join("members").join("m-a");
        let m_b_dir = dir.path().join("members").join("m-b");
        fs::create_dir_all(&m_a_dir).unwrap();
        fs::create_dir_all(&m_b_dir).unwrap();

        let log_a = JsonlTreeEventLog::open_exclusive(
            m_a_dir.join("events.jsonl"),
            SessionOwnerInfo::current("test", None),
        )
        .unwrap();
        let a_u1 = make_user_ev(None, "msg 1", None, Some(1));
        let a_u1_id = log_a.append(a_u1).await.unwrap();
        let a_r1 = make_reply_ev(Some(&a_u1_id), "reply 1");
        let a_r1_id = log_a.append(a_r1).await.unwrap();
        drop(log_a);

        let log_b = JsonlTreeEventLog::open_exclusive(
            m_b_dir.join("events.jsonl"),
            SessionOwnerInfo::current("test", None),
        )
        .unwrap();
        let b_u2 = make_user_ev(None, "msg 2", None, Some(3));
        log_b.append(b_u2).await.unwrap();
        drop(log_b);

        let target_seq =
            resolve_room_feed_target_seq(&feed_path, None, Some("req-2"), 1, "msg 2").unwrap();
        assert_eq!(target_seq, 3);

        let (latest_seq, rewound) = rewind_room_session_offline(dir.path(), target_seq)
            .await
            .unwrap();
        assert_eq!(latest_seq, 2);
        assert_eq!(rewound, vec!["m-b".to_owned()]);
        assert_eq!(read_room_feed_entries(&feed_path).len(), 2);

        let log_a_after = JsonlTreeEventLog::open_read_only(m_a_dir.join("events.jsonl")).unwrap();
        assert_eq!(log_a_after.head().await.unwrap(), Some(a_r1_id));

        let log_b_after = JsonlTreeEventLog::open_read_only(m_b_dir.join("events.jsonl")).unwrap();
        assert_eq!(log_b_after.head().await.unwrap(), None);
    }

    #[tokio::test]
    async fn offline_room_rewind_fails_closed_without_truncating_feed_when_member_locked() {
        let dir = tempfile::tempdir().unwrap();
        let feed_path = dir.path().join("room_feed.jsonl");
        let entries = vec![
            RoomFeedEntry {
                seq: 1,
                kind: RoomFeedKind::User,
                member_id: None,
                handle: None,
                target_handles: vec!["a".into()],
                text: "msg 1".into(),
                timestamp: Utc::now().to_rfc3339(),
                task_worktree: None,
                request_id: Some("req-1".into()),
            },
            RoomFeedEntry {
                seq: 2,
                kind: RoomFeedKind::User,
                member_id: None,
                handle: None,
                target_handles: vec!["a".into()],
                text: "msg 2".into(),
                timestamp: Utc::now().to_rfc3339(),
                task_worktree: None,
                request_id: Some("req-2".into()),
            },
        ];
        {
            let mut f = fs::File::create(&feed_path).unwrap();
            for e in &entries {
                serde_json::to_writer(&mut f, e).unwrap();
                writeln!(f).unwrap();
            }
        }

        let m_a_dir = dir.path().join("members").join("m-a");
        fs::create_dir_all(&m_a_dir).unwrap();
        let held_lock = JsonlTreeEventLog::open_exclusive(
            m_a_dir.join("events.jsonl"),
            SessionOwnerInfo::current("live-room-owner", None),
        )
        .unwrap();
        let u1 = make_user_ev(None, "msg 1", None, Some(1));
        held_lock.append(u1).await.unwrap();

        let err = rewind_room_session_offline(dir.path(), 2)
            .await
            .expect_err("must fail closed while member exclusive lock is held");
        assert!(err.contains("lock member log"), "unexpected error: {err}");
        // room_feed.jsonl must remain completely untouched when locking fails.
        assert_eq!(read_room_feed_entries(&feed_path).len(), 2);
        drop(held_lock);
    }
}
