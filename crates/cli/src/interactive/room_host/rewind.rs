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
    // 1. Advance rewind epoch and wake any cross-slot `exec_lock` waiters so in-flight Lead
    //    delegations immediately unwind (preventing AB-BA deadlock), drop pending approvals
    //    fail-closed, and cancel every slot.
    shared.rewind_epoch.fetch_add(1, Ordering::SeqCst);
    shared.rewind_notify.notify_waiters();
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

    // 2. Two-phase atomic rewind: inspect `target_ts` and lock/plan ALL online AND disk-only
    //    (previously removed) member logs BEFORE mutating `room_feed.jsonl`, so any lock/I/O
    //    error fails closed with zero split-brain between feed and member histories.
    let target_ts = {
        let feed = shared.feed.lock().await;
        feed.first_entry_from_seq(target_seq)
            .and_then(|entry| DateTime::parse_from_rfc3339(&entry.timestamp).ok())
            .map(|dt| dt.with_timezone(&Utc))
    };

    enum OnlineSlotPlan {
        Live(MemberRollbackPlan),
        DiskLog(Box<JsonlTreeEventLog>, MemberRollbackPlan),
        None,
    }

    let mut active_dir_names = std::collections::HashSet::new();
    let mut online_plans = Vec::with_capacity(ordered_slots.len());
    for slot in &ordered_slots {
        let spec = slot.spec_snapshot();
        let dir_name = safe_member_dir_name(&spec.id);
        active_dir_names.insert(dir_name.clone());
        let log_path = shared
            .session_dir
            .join("members")
            .join(&dir_name)
            .join("events.jsonl");

        let rt_guard = slot.runtime.lock().await;
        let plan = match rt_guard.as_ref() {
            Some(MemberRuntime::Native(native)) => {
                let lineage = read_active_lineage(native.controller.event_log().as_ref()).await?;
                OnlineSlotPlan::Live(compute_member_rollback_plan(&lineage, target_seq, target_ts))
            }
            Some(MemberRuntime::Acp(acp)) => {
                let lineage = read_active_lineage(acp.event_log.as_ref()).await?;
                OnlineSlotPlan::Live(compute_member_rollback_plan(&lineage, target_seq, target_ts))
            }
            None => {
                if log_path.is_file() {
                    let log = JsonlTreeEventLog::open_exclusive(
                        &log_path,
                        SessionOwnerInfo::current("room-member-rewind", None),
                    )?;
                    let lineage = read_active_lineage(&log).await?;
                    let p = compute_member_rollback_plan(&lineage, target_seq, target_ts);
                    OnlineSlotPlan::DiskLog(Box::new(log), p)
                } else {
                    OnlineSlotPlan::None
                }
            }
        };
        online_plans.push((spec, rt_guard, plan));
    }

    // Also lock and plan any removed/offline member directories on disk so re-adding a preset
    // member with the same ID can never resurrect un-rewound history.
    let mut orphan_disk_plans: Vec<(String, JsonlTreeEventLog, MemberRollbackPlan)> = Vec::new();
    let members_root = shared.session_dir.join("members");
    if members_root.is_dir()
        && let Ok(entries) = std::fs::read_dir(&members_root)
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_owned();
            if dir_name.is_empty()
                || dir_name.starts_with('_')
                || active_dir_names.contains(&dir_name)
            {
                continue;
            }
            let log_path = path.join("events.jsonl");
            if !log_path.is_file() {
                continue;
            }
            let log = JsonlTreeEventLog::open_exclusive(
                &log_path,
                SessionOwnerInfo::current("room-member-rewind", None),
            )?;
            let lineage = read_active_lineage(&log).await?;
            let p = compute_member_rollback_plan(&lineage, target_seq, target_ts);
            orphan_disk_plans.push((dir_name, log, p));
        }
    }

    // Phase 2: All member locks and plans succeeded — now atomically truncate `room_feed.jsonl`
    // and apply every planned `.head` rollback.
    let new_latest_seq = {
        let mut feed = shared.feed.lock().await;
        feed.truncate_before_seq(target_seq)?
    };

    let mut rewound_members = Vec::new();
    for (slot, (spec, mut rt_guard, plan)) in ordered_slots.iter().zip(online_plans) {
        let mut was_rewound = false;
        match (rt_guard.as_mut(), plan) {
            (
                Some(MemberRuntime::Native(native)),
                OnlineSlotPlan::Live(MemberRollbackPlan::RollbackTo(target_head)),
            ) => {
                native.controller.rollback_to_head(target_head).await?;
                while native.events.try_recv().is_ok() {}
                was_rewound = true;
            }
            (
                Some(MemberRuntime::Acp(acp)),
                OnlineSlotPlan::Live(MemberRollbackPlan::RollbackTo(target_head)),
            ) => {
                acp.event_log.set_head(target_head).await?;
                if let Some(old) = rt_guard.take() {
                    old.shutdown().await;
                }
                was_rewound = true;
            }
            (_, OnlineSlotPlan::DiskLog(log, MemberRollbackPlan::RollbackTo(target_head))) => {
                log.set_head(target_head).await?;
                was_rewound = true;
            }
            _ => {}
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

    for (dir_name, log, plan) in orphan_disk_plans {
        if let MemberRollbackPlan::RollbackTo(target_head) = plan {
            log.set_head(target_head).await?;
            rewound_members.push(dir_name);
        }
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
