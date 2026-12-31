//! Coordinated in-process Room Rewind (`LocalSessionInput::RoomRewind`).
//!
//! Cancels active member turns, atomically truncates `room_feed.jsonl`, rolls back every
//! affected Native and ACP member's `events.jsonl` `.head` (resetting live ACP sessions so
//! stale remote memory is discarded), and clamps every member's `last_seen_seq` watermark.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Result;
use chrono::{DateTime, Utc};
use qioqio_core::{EventLog, JsonlTreeEventLog, SessionOwnerInfo};
use qioqio_daemon::local_session::{LocalSessionOutput, RoomMemberState};
use qioqio_daemon::room_rewind::{MemberRollbackPlan, compute_member_rollback_plan};

use super::RoomShared;
use super::member::{MemberRuntime, MemberSlot, safe_member_dir_name};

pub(super) async fn handle_room_rewind(
    shared: &Arc<RoomShared>,
    request_id: String,
    target_seq: u64,
) -> Result<()> {
    match execute_room_rewind(shared, target_seq).await {
        Ok((latest_seq, rewound_members)) => shared.output.emit(&LocalSessionOutput::RoomRewound {
            request_id,
            latest_seq,
            rewound_members,
            error: None,
        }),
        Err(err) => shared.output.emit(&LocalSessionOutput::RoomRewound {
            request_id,
            latest_seq: shared.feed.lock().await.latest_seq(),
            rewound_members: Vec::new(),
            error: Some(shared.redactor.redact_str(&err.to_string())),
        }),
    }
}

async fn execute_room_rewind(
    shared: &Arc<RoomShared>,
    target_seq: u64,
) -> Result<(u64, Vec<String>)> {
    // 1. Advance rewind epoch so any in-flight turn racing to finish cannot append stale replies
    //    into `room_feed.jsonl`, drop pending approvals fail-closed, and cancel every slot.
    shared.rewind_epoch.fetch_add(1, Ordering::SeqCst);
    {
        let mut pending = shared
            .pending_approvals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.clear();
    }

    let ordered_slots: Vec<Arc<MemberSlot>> = {
        let map = shared.members.lock().await;
        let order = shared.member_order.lock().await;
        let mut slots = Vec::with_capacity(map.len());
        for id in order.iter() {
            if let Some(slot) = map.get(id) {
                slots.push(Arc::clone(slot));
            }
        }
        for (id, slot) in map.iter() {
            if !order.contains(id) {
                slots.push(Arc::clone(slot));
            }
        }
        slots
    };

    for slot in &ordered_slots {
        let _ = slot.signal_cancel();
    }

    // Hold every member's exec_lock simultaneously (in deterministic member_order) so zero
    // member turns can start or mutate `events.jsonl` / `room_feed.jsonl` mid-rewind.
    let mut exec_guards = Vec::with_capacity(ordered_slots.len());
    for slot in &ordered_slots {
        exec_guards.push(slot.exec_lock.lock().await);
    }

    // 2. Capture target timestamp for legacy logs and atomically truncate `room_feed.jsonl`.
    let (new_latest_seq, target_ts) = {
        let mut feed = shared.feed.lock().await;
        let target_ts = feed
            .first_entry_from_seq(target_seq)
            .and_then(|entry| DateTime::parse_from_rfc3339(&entry.timestamp).ok())
            .map(|dt| dt.with_timezone(&Utc));
        let latest = feed.truncate_before_seq(target_seq)?;
        (latest, target_ts)
    };

    // 3. Rewind every affected member's private event log and live runtime, then clamp watermarks.
    let mut rewound_members = Vec::new();
    for slot in &ordered_slots {
        let spec = slot.spec_snapshot();
        let member_dir = shared
            .session_dir
            .join("members")
            .join(safe_member_dir_name(&spec.id));
        let log_path = member_dir.join("events.jsonl");

        let mut rt_guard = slot.runtime.lock().await;
        let mut was_rewound = false;

        match rt_guard.as_mut() {
            Some(MemberRuntime::Native(native)) => {
                let lineage = read_active_lineage(native.controller.event_log().as_ref()).await?;
                if let MemberRollbackPlan::RollbackTo(target_head) =
                    compute_member_rollback_plan(&lineage, target_seq, target_ts)
                {
                    native.controller.rollback_to_head(target_head).await?;
                    while native.events.try_recv().is_ok() {}
                    was_rewound = true;
                }
            }
            Some(MemberRuntime::Acp(acp)) => {
                let lineage = read_active_lineage(acp.event_log.as_ref()).await?;
                if let MemberRollbackPlan::RollbackTo(target_head) =
                    compute_member_rollback_plan(&lineage, target_seq, target_ts)
                {
                    acp.event_log.set_head(target_head).await?;
                    // Tear down the warm persistent ACP runtime so its remote `acp_session_id`
                    // memory is completely dropped; the next turn will lazily spawn a clean
                    // `session/new` seeded from the rewound `events.jsonl` `.head`.
                    if let Some(old) = rt_guard.take() {
                        old.shutdown().await;
                    }
                    was_rewound = true;
                }
            }
            None => {
                if log_path.is_file() {
                    let log = JsonlTreeEventLog::open_exclusive(
                        &log_path,
                        SessionOwnerInfo::current("room-member-rewind", None),
                    )?;
                    let lineage = read_active_lineage(&log).await?;
                    if let MemberRollbackPlan::RollbackTo(target_head) =
                        compute_member_rollback_plan(&lineage, target_seq, target_ts)
                    {
                        log.set_head(target_head).await?;
                        was_rewound = true;
                    }
                }
            }
        }
        drop(rt_guard);

        let clamped_seq = if was_rewound {
            let feed = shared.feed.lock().await;
            feed.last_seq_for_member(&spec.id).min(new_latest_seq)
        } else {
            slot.last_seen_seq.load(Ordering::SeqCst).min(new_latest_seq)
        };
        slot.last_seen_seq.store(clamped_seq, Ordering::SeqCst);

        if was_rewound {
            rewound_members.push(spec.id.clone());
        }
        let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
            member_id: spec.id,
            handle: spec.handle,
            state: RoomMemberState::Idle,
            active_tool: None,
            turn_id: None,
        });
    }

    drop(exec_guards);
    Ok((new_latest_seq, rewound_members))
}

async fn read_active_lineage(log: &dyn EventLog) -> Result<Vec<qioqio_core::EventEnvelope>> {
    match log.head().await? {
        Some(hid) => Ok(log.lineage(&hid).await?),
        None => Ok(Vec::new()),
    }
}
