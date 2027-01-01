//! Room Lead member memory & session lifecycle control (`manage_room_member_memory`).
//!
//! Supports `inspect`, `compact`, `rewrite`, `clear`, and `new_session` across both Native and
//! external persistent ACP Room members while preserving Single Authoritative Session Ownership
//! (`slot.exec_lock`) and Three-Layer Data Separation (`events.jsonl` vs `CompactionCheckpoint`
//! vs `room_feed.jsonl` `last_seen_seq`).

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result};
use chrono::Utc;
use qioqio_core::{
    AgentId, ChatMessage, CoreError, CoreResult, EventEnvelope, EventId, EventLog, EventPayload,
    ExecutorKind, JsonlTreeEventLog, Role, SessionId, SessionOwnerInfo, estimate_input_tokens,
};
use qioqio_daemon::local_session::{LocalSessionOutput, RoomMemberSpec, RoomMemberState};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    RoomMemberMemoryAction, RoomMemberMemoryEntryPreview, RoomMemberMemoryOutcome,
    RoomMemberMemoryRequest,
};
use tokio_util::sync::CancellationToken;

use crate::interactive::history::rebuild_messages_from_lineage;
use crate::policy::SecretRedactor;

use super::RoomShared;
use super::dispatch::lookup_slot;
use super::member::{MemberRuntime, MemberSlot, safe_member_dir_name};

const DEFAULT_COMPACT_KEEP_RECENT: usize = 4;
const MAX_INSPECT_PREVIEWS: usize = 12;
const MAX_PREVIEW_CHARS: usize = 240;
const MAX_DIGEST_CHARS: usize = 4_000;

pub(super) async fn manage_room_member_memory_slot(
    shared: &Arc<RoomShared>,
    handle: &str,
    req: &RoomMemberMemoryRequest,
    cancel: CancellationToken,
) -> CoreResult<RoomMemberMemoryOutcome> {
    let Some(slot) = lookup_slot(shared, handle).await else {
        return Err(CoreError::NotFound(format!(
            "room member '@{}' not found",
            handle.trim().trim_start_matches('@')
        )));
    };
    let spec = slot.spec_snapshot();
    if spec.is_lead {
        return Err(CoreError::InvalidState(
            "lead member cannot manage its own memory via manage_room_member_memory; target a non-lead room member"
                .to_owned(),
        ));
    }

    let member_dir = shared
        .session_dir
        .join("members")
        .join(safe_member_dir_name(&spec.id));
    let log_path = member_dir.join("events.jsonl");

    if req.action == RoomMemberMemoryAction::Inspect {
        let is_busy = slot.is_turn_in_flight();
        let runtime_active = slot.runtime.try_lock().map_or(is_busy, |g| g.is_some());
        let lineage = read_lineage_readonly(&log_path);
        let msgs = rebuild_messages_from_lineage(&lineage, &[]);
        let est_tokens = estimate_messages_tokens(&msgs);
        let latest_summary = latest_compaction_summary(&lineage, &shared.redactor);
        let previews = build_message_previews(&msgs, &shared.redactor);
        let room_latest_seq = shared.feed.lock().await.latest_seq();
        let last_seen_seq = slot.last_seen_seq.load(Ordering::SeqCst);
        return Ok(RoomMemberMemoryOutcome {
            member_id: spec.id,
            handle: spec.handle,
            executor: spec.executor,
            action: RoomMemberMemoryAction::Inspect,
            applied: true,
            runtime_active,
            is_busy,
            before_messages: msgs.len(),
            after_messages: msgs.len(),
            before_estimated_tokens: est_tokens,
            after_estimated_tokens: est_tokens,
            last_seen_seq,
            room_latest_seq,
            checkpoint_event_id: latest_compaction_id(&lineage),
            archived_session_dir: None,
            summary: latest_summary,
            recent_messages: previews,
            note: None,
        });
    }

    if slot.is_turn_in_flight() {
        if !req.force {
            return Err(CoreError::InvalidState(format!(
                "room member '@{}' is currently running a turn; wait via wait_subagent or pass force=true to cancel before action='{}'",
                spec.handle,
                req.action.as_str()
            )));
        }
        shared.drop_pending_approvals_for_member(&spec.id);
        let _ = slot.signal_cancel();
    }

    let start_rewind_epoch = shared.rewind_epoch.load(Ordering::SeqCst);
    let _exec_guard = loop {
        if cancel.is_cancelled()
            || shared.room_cancel.is_cancelled()
            || shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch
        {
            return Err(CoreError::Cancelled);
        }
        let notified = shared.rewind_notify.notified();
        tokio::select! {
            guard = slot.exec_lock.lock() => break guard,
            _ = cancel.cancelled() => return Err(CoreError::Cancelled),
            _ = shared.room_cancel.cancelled() => return Err(CoreError::Cancelled),
            _ = notified => {
                if shared.rewind_epoch.load(Ordering::SeqCst) != start_rewind_epoch {
                    return Err(CoreError::Cancelled);
                }
            }
        }
    };
    let spec = slot.spec_snapshot();
    let room_latest_seq = shared.feed.lock().await.latest_seq();

    let result = match req.action {
        RoomMemberMemoryAction::Inspect => unreachable!(),
        RoomMemberMemoryAction::Compact => {
            apply_compact(shared, &slot, &spec, &log_path, req, room_latest_seq).await
        }
        RoomMemberMemoryAction::Rewrite => {
            apply_rewrite(shared, &slot, &spec, &log_path, req, room_latest_seq).await
        }
        RoomMemberMemoryAction::Clear => {
            apply_clear(&slot, &spec, &log_path, req, room_latest_seq).await
        }
        RoomMemberMemoryAction::NewSession => {
            apply_new_session(shared, &slot, &spec, &member_dir, &log_path, req, room_latest_seq)
                .await
        }
    }
    .map_err(|err| CoreError::InvalidState(shared.redactor.redact_str(&err.to_string())))?;

    let _ = shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
        member_id: spec.id.clone(),
        handle: spec.handle.clone(),
        state: RoomMemberState::Idle,
        active_tool: None,
        turn_id: None,
    });
    if result.applied {
        let notice = format!(
            "Room Lead applied memory action '{}' to @{} ({} → {} messages).",
            result.action.as_str(),
            spec.handle,
            result.before_messages,
            result.after_messages,
        );
        let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
            message: notice,
        });
    }
    Ok(result)
}

async fn apply_compact(
    shared: &Arc<RoomShared>,
    slot: &Arc<MemberSlot>,
    spec: &RoomMemberSpec,
    log_path: &Path,
    req: &RoomMemberMemoryRequest,
    room_latest_seq: u64,
) -> Result<RoomMemberMemoryOutcome> {
    let mut rt_guard = slot.runtime.lock().await;
    let custom_summary = req
        .memory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| shared.redactor.redact_str(s));

    // When a Native member runtime is already warm and no manual summary override is given,
    // delegate directly to its authoritative `compact_structured` engine (real M05 compaction).
    if custom_summary.is_none()
        && let Some(MemberRuntime::Native(native)) = rt_guard.as_mut()
    {
        let out = native
            .controller
            .compact_structured(
                req.target_tokens,
                req.keep_recent,
                Some(format!("lead-compact-{}", SessionId::new())),
            )
            .await?;
        while native.events.try_recv().is_ok() {}
        // Preserve `last_seen_seq` on compaction (unless `replay_room_history` is requested) so
        // unseen public messages posted after the member's last turn are never skipped.
        let next_seq = update_watermark(slot, room_latest_seq, req.replay_room_history, false);
        return Ok(RoomMemberMemoryOutcome {
            member_id: spec.id.clone(),
            handle: spec.handle.clone(),
            executor: spec.executor.clone(),
            action: RoomMemberMemoryAction::Compact,
            applied: out.compacted,
            runtime_active: true,
            is_busy: false,
            before_messages: out.before_messages,
            after_messages: out.after_messages,
            before_estimated_tokens: out.before_estimated_tokens,
            after_estimated_tokens: out.after_estimated_tokens,
            last_seen_seq: next_seq,
            room_latest_seq,
            checkpoint_event_id: out.checkpoint_event_id,
            archived_session_dir: None,
            summary: out.summary.map(|s| shared.redactor.redact_str(&s)),
            recent_messages: Vec::new(),
            note: out.reason,
        });
    }

    let (before_lineage, before_head) = read_slot_lineage(rt_guard.as_ref(), log_path).await?;
    let before_msgs = rebuild_messages_from_lineage(&before_lineage, &[]);
    let before_tokens = estimate_messages_tokens(&before_msgs);
    let keep_recent = req.keep_recent.unwrap_or(DEFAULT_COMPACT_KEEP_RECENT);

    if custom_summary.is_none() && before_msgs.len() <= keep_recent {
        let next_seq = update_watermark(slot, room_latest_seq, req.replay_room_history, false);
        return Ok(RoomMemberMemoryOutcome {
            member_id: spec.id.clone(),
            handle: spec.handle.clone(),
            executor: spec.executor.clone(),
            action: RoomMemberMemoryAction::Compact,
            applied: false,
            runtime_active: rt_guard.is_some(),
            is_busy: false,
            before_messages: before_msgs.len(),
            after_messages: before_msgs.len(),
            before_estimated_tokens: before_tokens,
            after_estimated_tokens: before_tokens,
            last_seen_seq: next_seq,
            room_latest_seq,
            checkpoint_event_id: None,
            archived_session_dir: None,
            summary: None,
            recent_messages: build_message_previews(&before_msgs, &shared.redactor),
            note: Some(format!(
                "Nothing to compact (active history has {} message(s), keep_recent={keep_recent}). Pass action='rewrite' or a custom 'memory' summary to replace context explicitly.",
                before_msgs.len()
            )),
        });
    }

    let split_idx = before_msgs.len().saturating_sub(keep_recent);
    let summary = custom_summary.unwrap_or_else(|| {
        build_deterministic_member_digest(&before_msgs[..split_idx], &shared.redactor)
    });
    let kept_messages = sanitize_kept_tail(&before_msgs[split_idx..]);
    let (ckpt_id, runtime_active) =
        write_checkpoint_and_sync(&mut rt_guard, spec, log_path, before_head, summary.clone(), kept_messages)
            .await?;

    let (after_lineage, _) = read_slot_lineage(rt_guard.as_ref(), log_path).await?;
    let after_msgs = rebuild_messages_from_lineage(&after_lineage, &[]);
    let after_tokens = estimate_messages_tokens(&after_msgs);
    // Preserve `last_seen_seq` on compaction so unseen public feed entries are never skipped.
    let next_seq = update_watermark(slot, room_latest_seq, req.replay_room_history, false);

    Ok(RoomMemberMemoryOutcome {
        member_id: spec.id.clone(),
        handle: spec.handle.clone(),
        executor: spec.executor.clone(),
        action: RoomMemberMemoryAction::Compact,
        applied: true,
        runtime_active,
        is_busy: false,
        before_messages: before_msgs.len(),
        after_messages: after_msgs.len(),
        before_estimated_tokens: before_tokens,
        after_estimated_tokens: after_tokens,
        last_seen_seq: next_seq,
        room_latest_seq,
        checkpoint_event_id: Some(ckpt_id.as_str().to_owned()),
        archived_session_dir: None,
        summary: Some(summary),
        recent_messages: build_message_previews(&after_msgs, &shared.redactor),
        note: None,
    })
}

async fn apply_rewrite(
    shared: &Arc<RoomShared>,
    slot: &Arc<MemberSlot>,
    spec: &RoomMemberSpec,
    log_path: &Path,
    req: &RoomMemberMemoryRequest,
    room_latest_seq: u64,
) -> Result<RoomMemberMemoryOutcome> {
    let raw_memory = req
        .memory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("action='rewrite' requires non-empty 'memory'")?;
    let redacted_memory = shared.redactor.redact_str(raw_memory);

    let mut rt_guard = slot.runtime.lock().await;
    let (before_lineage, before_head) = read_slot_lineage(rt_guard.as_ref(), log_path).await?;
    let before_msgs = rebuild_messages_from_lineage(&before_lineage, &[]);
    let before_tokens = estimate_messages_tokens(&before_msgs);

    let keep_recent = req.keep_recent.unwrap_or(0);
    let kept_messages = if keep_recent == 0 {
        Vec::new()
    } else {
        let start = before_msgs.len().saturating_sub(keep_recent);
        sanitize_kept_tail(&before_msgs[start..])
    };

    let (ckpt_id, runtime_active) = write_checkpoint_and_sync(
        &mut rt_guard,
        spec,
        log_path,
        before_head,
        redacted_memory.clone(),
        kept_messages,
    )
    .await?;

    let (after_lineage, _) = read_slot_lineage(rt_guard.as_ref(), log_path).await?;
    let after_msgs = rebuild_messages_from_lineage(&after_lineage, &[]);
    let after_tokens = estimate_messages_tokens(&after_msgs);
    // Preserve `last_seen_seq` on compaction so unseen public feed entries are never skipped.
    let next_seq = update_watermark(slot, room_latest_seq, req.replay_room_history, false);

    Ok(RoomMemberMemoryOutcome {
        member_id: spec.id.clone(),
        handle: spec.handle.clone(),
        executor: spec.executor.clone(),
        action: RoomMemberMemoryAction::Rewrite,
        applied: true,
        runtime_active,
        is_busy: false,
        before_messages: before_msgs.len(),
        after_messages: after_msgs.len(),
        before_estimated_tokens: before_tokens,
        after_estimated_tokens: after_tokens,
        last_seen_seq: next_seq,
        room_latest_seq,
        checkpoint_event_id: Some(ckpt_id.as_str().to_owned()),
        archived_session_dir: None,
        summary: Some(redacted_memory),
        recent_messages: build_message_previews(&after_msgs, &shared.redactor),
        note: None,
    })
}

async fn apply_clear(
    slot: &Arc<MemberSlot>,
    spec: &RoomMemberSpec,
    log_path: &Path,
    req: &RoomMemberMemoryRequest,
    room_latest_seq: u64,
) -> Result<RoomMemberMemoryOutcome> {
    let mut rt_guard = slot.runtime.lock().await;
    let (before_lineage, _) = read_slot_lineage(rt_guard.as_ref(), log_path).await?;
    let before_msgs = rebuild_messages_from_lineage(&before_lineage, &[]);
    let before_tokens = estimate_messages_tokens(&before_msgs);

    // Tear down any warm Native or persistent ACP runtime so in-memory / remote ACP state is dropped.
    if let Some(old) = rt_guard.take() {
        old.shutdown().await;
    }
    if log_path.is_file() {
        let log = JsonlTreeEventLog::open_exclusive(
            log_path,
            SessionOwnerInfo::current("room-member-memory-clear", None),
        )?;
        log.set_head(None).await?;
    }
    let next_seq = update_watermark(slot, room_latest_seq, req.replay_room_history, true);

    Ok(RoomMemberMemoryOutcome {
        member_id: spec.id.clone(),
        handle: spec.handle.clone(),
        executor: spec.executor.clone(),
        action: RoomMemberMemoryAction::Clear,
        applied: true,
        runtime_active: false,
        is_busy: false,
        before_messages: before_msgs.len(),
        after_messages: 0,
        before_estimated_tokens: before_tokens,
        after_estimated_tokens: 0,
        last_seen_seq: next_seq,
        room_latest_seq,
        checkpoint_event_id: None,
        archived_session_dir: None,
        summary: None,
        recent_messages: Vec::new(),
        note: Some(
            "Cleared active memory head and shut down warm runtime (append-only log preserved)."
                .to_owned(),
        ),
    })
}

async fn apply_new_session(
    shared: &Arc<RoomShared>,
    slot: &Arc<MemberSlot>,
    spec: &RoomMemberSpec,
    member_dir: &Path,
    log_path: &Path,
    req: &RoomMemberMemoryRequest,
    room_latest_seq: u64,
) -> Result<RoomMemberMemoryOutcome> {
    let mut rt_guard = slot.runtime.lock().await;
    let (before_lineage, _) = read_slot_lineage(rt_guard.as_ref(), log_path).await?;
    let before_msgs = rebuild_messages_from_lineage(&before_lineage, &[]);
    let before_tokens = estimate_messages_tokens(&before_msgs);

    if let Some(old) = rt_guard.take() {
        old.shutdown().await;
    }
    slot.runtime_generation.fetch_add(1, Ordering::SeqCst);

    let archived_session_dir = if member_dir.exists() {
        let archive_root = shared.session_dir.join("members").join("_archived");
        fs::create_dir_all(&archive_root)?;
        let nonce: String = SessionId::new()
            .as_str()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(6)
            .collect();
        let archive_name = format!(
            "{}-{}-{nonce}",
            safe_member_dir_name(&spec.id),
            Utc::now().format("%Y%m%dT%H%M%SZ"),
        );
        let dest = archive_root.join(archive_name);
        match fs::rename(member_dir, &dest) {
            Ok(()) => Some(dest.display().to_string()),
            Err(_) => {
                let _ = fs::remove_dir_all(member_dir);
                None
            }
        }
    } else {
        None
    };

    fs::create_dir_all(member_dir)
        .with_context(|| format!("create fresh member dir '{}'", member_dir.display()))?;

    let seed_memory = req
        .memory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| shared.redactor.redact_str(s));

    let mut checkpoint_event_id = None;
    let mut after_msgs = Vec::new();
    if let Some(ref seed) = seed_memory {
        let (ckpt_id, _) =
            write_checkpoint_and_sync(&mut rt_guard, spec, log_path, None, seed.clone(), Vec::new())
                .await?;
        checkpoint_event_id = Some(ckpt_id.as_str().to_owned());
        let (after_lineage, _) = read_slot_lineage(rt_guard.as_ref(), log_path).await?;
        after_msgs = rebuild_messages_from_lineage(&after_lineage, &[]);
    }
    let after_tokens = estimate_messages_tokens(&after_msgs);
    // Preserve `last_seen_seq` on compaction so unseen public feed entries are never skipped.
    let next_seq = update_watermark(slot, room_latest_seq, req.replay_room_history, false);

    Ok(RoomMemberMemoryOutcome {
        member_id: spec.id.clone(),
        handle: spec.handle.clone(),
        executor: spec.executor.clone(),
        action: RoomMemberMemoryAction::NewSession,
        applied: true,
        runtime_active: false,
        is_busy: false,
        before_messages: before_msgs.len(),
        after_messages: after_msgs.len(),
        before_estimated_tokens: before_tokens,
        after_estimated_tokens: after_tokens,
        last_seen_seq: next_seq,
        room_latest_seq,
        checkpoint_event_id,
        archived_session_dir,
        summary: seed_memory,
        recent_messages: build_message_previews(&after_msgs, &shared.redactor),
        note: Some(
            "Started a fresh isolated member session; next turn will spawn a clean runtime."
                .to_owned(),
        ),
    })
}

async fn write_checkpoint_and_sync(
    rt_guard: &mut Option<MemberRuntime>,
    spec: &RoomMemberSpec,
    log_path: &Path,
    before_head: Option<EventId>,
    summary: String,
    kept_messages: Vec<ChatMessage>,
) -> Result<(EventId, bool)> {
    let pruned_up_to = before_head
        .clone()
        .unwrap_or_else(|| EventId::from_string("none"));
    let exec_kind = if spec.executor.trim().eq_ignore_ascii_case("native") {
        ExecutorKind::Native
    } else {
        ExecutorKind::Acp {
            adapter: spec
                .executor
                .trim()
                .strip_prefix("acp:")
                .unwrap_or(spec.executor.trim())
                .to_owned(),
        }
    };
    let ckpt = EventEnvelope::new(
        before_head,
        AgentId::from_string(spec.handle.clone()),
        exec_kind,
        EventPayload::CompactionCheckpoint {
            summary,
            pruned_up_to,
            pinned_constraints_hash: String::new(),
            kept_messages,
            request_id: Some(format!("lead-mem-{}", SessionId::new())),
        },
    );

    match rt_guard.as_mut() {
        Some(MemberRuntime::Native(native)) => {
            let ckpt_id = native.controller.event_log().append(ckpt).await?;
            native.controller.rollback_to_head(Some(ckpt_id.clone())).await?;
            while native.events.try_recv().is_ok() {}
            Ok((ckpt_id, true))
        }
        Some(MemberRuntime::Acp(acp)) => {
            let ckpt_id = acp.event_log.append(ckpt).await?;
            // Tear down warm persistent ACP runtime so its remote session drops stale memory
            // and the next turn launches a fresh `session/new` seeded from this checkpoint.
            if let Some(old) = rt_guard.take() {
                old.shutdown().await;
            }
            Ok((ckpt_id, false))
        }
        None => {
            if let Some(parent) = log_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let log = JsonlTreeEventLog::open_exclusive(
                log_path,
                SessionOwnerInfo::current("room-member-memory", None),
            )?;
            let ckpt_id = log.append(ckpt).await?;
            Ok((ckpt_id, false))
        }
    }
}

async fn read_slot_lineage(
    rt: Option<&MemberRuntime>,
    log_path: &Path,
) -> Result<(Vec<EventEnvelope>, Option<EventId>)> {
    match rt {
        Some(MemberRuntime::Native(native)) => {
            let log = native.controller.event_log();
            let head = log.head().await?;
            let lineage = match &head {
                Some(hid) => log.lineage(hid).await?,
                None => Vec::new(),
            };
            Ok((lineage, head))
        }
        Some(MemberRuntime::Acp(acp)) => {
            let head = acp.event_log.head().await?;
            let lineage = match &head {
                Some(hid) => acp.event_log.lineage(hid).await?,
                None => Vec::new(),
            };
            Ok((lineage, head))
        }
        None => {
            if !log_path.is_file() {
                return Ok((Vec::new(), None));
            }
            let log = JsonlTreeEventLog::open_exclusive(
                log_path,
                SessionOwnerInfo::current("room-member-memory-read", None),
            )?;
            let head = log.head().await?;
            let lineage = match &head {
                Some(hid) => log.lineage(hid).await?,
                None => Vec::new(),
            };
            Ok((lineage, head))
        }
    }
}

/// Lock-free read-only lineage loader for `inspect`, safe even while the member is busy.
fn read_lineage_readonly(events_path: &Path) -> Vec<EventEnvelope> {
    if !events_path.is_file() {
        return Vec::new();
    }
    let Ok(file) = fs::File::open(events_path) else {
        return Vec::new();
    };
    let mut ordered = Vec::new();
    let mut by_id = HashMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(env) = serde_json::from_str::<EventEnvelope>(trimmed) {
            by_id.insert(env.id.to_string(), ordered.len());
            ordered.push(env);
        }
    }
    if ordered.is_empty() {
        return Vec::new();
    }
    let head_path = events_path.with_extension("jsonl.head");
    let head_id = fs::read_to_string(&head_path).ok().and_then(|raw| {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            // Explicit `{"head": null}` represents a cleared active head!
            return val
                .get("head")
                .and_then(|h| h.as_str())
                .map(str::to_owned);
        }
        let t = raw.trim();
        (!t.is_empty()).then(|| t.to_owned())
    });

    if head_path.is_file() && head_id.is_none() {
        return Vec::new();
    }
    let Some(tip) = head_id.or_else(|| ordered.last().map(|e| e.id.to_string())) else {
        return Vec::new();
    };
    if !by_id.contains_key(&tip) {
        return Vec::new();
    }
    let mut chain = Vec::new();
    let mut cursor = Some(tip);
    let mut steps = 0usize;
    while let Some(id) = cursor {
        steps += 1;
        if steps > ordered.len() {
            break;
        }
        let Some(&idx) = by_id.get(&id) else {
            break;
        };
        chain.push(ordered[idx].clone());
        cursor = ordered[idx].parent_id.as_ref().map(ToString::to_string);
    }
    chain.reverse();
    chain
}

fn update_watermark(
    slot: &MemberSlot,
    room_latest_seq: u64,
    replay_room_history: bool,
    advance_default: bool,
) -> u64 {
    if replay_room_history {
        slot.last_seen_seq.store(0, Ordering::SeqCst);
        0
    } else if advance_default {
        slot.last_seen_seq
            .fetch_max(room_latest_seq, Ordering::SeqCst)
            .max(room_latest_seq)
    } else {
        slot.last_seen_seq.load(Ordering::SeqCst)
    }
}

fn estimate_messages_tokens(msgs: &[ChatMessage]) -> u64 {
    if msgs.is_empty() {
        0
    } else {
        estimate_input_tokens("", msgs, std::iter::empty())
    }
}

fn sanitize_kept_tail(slice: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut kept = slice.to_vec();
    while matches!(kept.first().map(|m| m.role), Some(Role::Tool)) {
        kept.remove(0);
    }
    kept
}

fn latest_compaction_summary(lineage: &[EventEnvelope], redactor: &SecretRedactor) -> Option<String> {
    lineage.iter().rev().find_map(|env| match &env.payload {
        EventPayload::CompactionCheckpoint { summary, .. } if !summary.trim().is_empty() => {
            Some(redactor.redact_str(summary))
        }
        _ => None,
    })
}

fn latest_compaction_id(lineage: &[EventEnvelope]) -> Option<String> {
    lineage.iter().rev().find_map(|env| match &env.payload {
        EventPayload::CompactionCheckpoint { .. } => Some(env.id.to_string()),
        _ => None,
    })
}

/// Strips injected `<room_context>...</room_context>` and `<room_blackboard>...</room_blackboard>`
/// headers before rendering previews or deterministic compaction digests so the actual user prompt
/// is never truncated away by static room roster boilerplate.
fn strip_room_prompt_scaffolds(raw: &str) -> String {
    let mut s = raw;
    loop {
        let trimmed = s.trim_start();
        let mut stripped = false;
        for (open, close) in [
            ("<room_context>", "</room_context>"),
            ("<room_blackboard>", "</room_blackboard>"),
        ] {
            if let Some(after_open) = trimmed.strip_prefix(open)
                && let Some(end_idx) = after_open.find(close)
            {
                s = &after_open[end_idx + close.len()..];
                stripped = true;
                break;
            }
        }
        if !stripped {
            return trimmed.to_owned();
        }
    }
}

fn build_message_previews(
    msgs: &[ChatMessage],
    redactor: &SecretRedactor,
) -> Vec<RoomMemberMemoryEntryPreview> {
    let start = msgs.len().saturating_sub(MAX_INSPECT_PREVIEWS);
    msgs.iter()
        .enumerate()
        .skip(start)
        .map(|(index, msg)| {
            let role = match msg.role {
                Role::System => "system".to_owned(),
                Role::User => "user".to_owned(),
                Role::Assistant => "assistant".to_owned(),
                Role::Tool => msg
                    .tool_name
                    .as_deref()
                    .map(|n| format!("tool:{n}"))
                    .unwrap_or_else(|| "tool".to_owned()),
            };
            let cleaned = strip_room_prompt_scaffolds(&msg.content);
            let compact: String = redactor
                .redact_str(&cleaned)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let mut preview: String = compact.chars().take(MAX_PREVIEW_CHARS).collect();
            if compact.chars().count() > MAX_PREVIEW_CHARS {
                preview.push('…');
            }
            RoomMemberMemoryEntryPreview {
                index,
                role,
                preview,
            }
        })
        .collect()
}

fn build_deterministic_member_digest(msgs: &[ChatMessage], redactor: &SecretRedactor) -> String {
    if msgs.is_empty() {
        return "Prior member context compacted (no earlier messages).".to_owned();
    }
    let mut lines = Vec::new();
    let mut chars = 0usize;
    for msg in msgs {
        let label = match msg.role {
            Role::System => "System",
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => msg.tool_name.as_deref().unwrap_or("Tool"),
        };
        let cleaned = strip_room_prompt_scaffolds(&msg.content);
        let compact: String = redactor
            .redact_str(&cleaned)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if compact.is_empty() {
            continue;
        }
        let clipped: String = compact.chars().take(280).collect();
        let entry = format!("- [{label}] {clipped}");
        let len = entry.chars().count() + 1;
        if !lines.is_empty() && chars + len > MAX_DIGEST_CHARS {
            lines.push(format!("... ({} earlier message(s) compacted)", msgs.len()));
            break;
        }
        chars += len;
        lines.push(entry);
    }
    if lines.is_empty() {
        "Prior member context compacted.".to_owned()
    } else {
        format!("Compacted member memory summary:\n{}", lines.join("\n"))
    }
}
