//! Room member dispatch, `@mention` target resolution, M11 `RoomMemberDispatcher` bridge,
//! and concurrent lifecycle operations (`RoomSend`, `RoomSteer`, `RoomCancel`, `Upsert`/`Remove`/`Reset`).

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use qioqio_core::{CoreError, CoreResult};
use qioqio_daemon::local_session::{
    LocalSessionOutput, RoomFeedKind, RoomMemberSpec, RoomMemberState, RoomTaskIsolation,
};
use qioqio_plugins::m11_multi_agent_orchestrator::{
    RoomMemberDispatcher, RoomMemberMemoryOutcome, RoomMemberMemoryRequest,
};
use qioqio_tools::{SubagentIsolation, SubagentOutcome, SubagentRequest};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::RoomShared;
use super::feed::{DEFAULT_DELTA_MAX_CHARS, DEFAULT_DELTA_MAX_ENTRIES};
use super::member::{
    MemberSlot, SteerDelivery, reset_slot_state, run_member_turn, shutdown_slot_runtime,
};

fn push_unique(resolved: &mut Vec<RoomMemberSpec>, spec: &RoomMemberSpec) {
    if !resolved.iter().any(|existing| existing.id == spec.id) {
        resolved.push(spec.clone());
    }
}

/// Resolves target room members for a `RoomSend` request.
///
/// Precedence:
/// 1. Explicit `target_member_ids` (matches `member.id` or case-insensitive `handle`, or `@all`/`all`).
/// 2. Inline `@all` or `@<handle>` mentions in `prompt`.
/// 3. `default_target_member_id`, else the room Lead (`is_lead == true`), else the first member.
pub(super) fn resolve_send_targets(
    members: &[RoomMemberSpec],
    default_target_member_id: Option<&str>,
    target_member_ids: &[String],
    prompt: &str,
) -> Vec<RoomMemberSpec> {
    if members.is_empty() {
        return Vec::new();
    }

    let mut resolved: Vec<RoomMemberSpec> = Vec::new();

    if !target_member_ids.is_empty() {
        for raw in target_member_ids {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(found) = find_spec(members, trimmed) {
                push_unique(&mut resolved, found);
            } else if trimmed.eq_ignore_ascii_case("@all") || trimmed.eq_ignore_ascii_case("all") {
                for m in members {
                    push_unique(&mut resolved, m);
                }
            }
        }
        return resolved;
    }

    // Parse inline `@mentions` when no explicit target_member_ids were supplied.
    // Scans handle-character boundaries (`[A-Za-z0-9_-]+`) so CJK punctuation (`@coder，请看`)
    // and leading wrappers (`(@coder)`) match reliably while emails and file paths do not.
    let chars: Vec<(usize, char)> = prompt.char_indices().collect();
    let mut idx = 0usize;
    while idx < chars.len() {
        let (_, ch) = chars[idx];
        if ch != '@' {
            idx += 1;
            continue;
        }
        let prev = idx.checked_sub(1).map(|i| chars[i].1);
        if prev.is_some_and(|p| {
            p.is_ascii_alphanumeric() || matches!(p, '_' | '.' | '+' | '%' | '-' | '/' | ':')
        }) {
            idx += 1;
            continue;
        }
        let start = idx + 1;
        let mut end = start;
        while end < chars.len() {
            let c = chars[end].1;
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                end += 1;
            } else {
                break;
            }
        }
        if end == start {
            idx += 1;
            continue;
        }
        let next = chars.get(end).map(|(_, c)| *c);
        let next_next = chars.get(end + 1).map(|(_, c)| *c);
        if matches!(next, Some('/' | '\\'))
            || (next == Some('.') && next_next.is_some_and(|c| c.is_ascii_alphanumeric()))
        {
            idx = end;
            continue;
        }
        let start_byte = chars[start].0;
        let end_byte = chars.get(end).map_or(prompt.len(), |(b, _)| *b);
        let cleaned = &prompt[start_byte..end_byte];
        if cleaned.eq_ignore_ascii_case("all") || cleaned.eq_ignore_ascii_case("everyone") {
            for m in members {
                push_unique(&mut resolved, m);
            }
        } else if let Some(found) = find_spec(members, cleaned) {
            push_unique(&mut resolved, found);
        }
        idx = end;
    }
    if !resolved.is_empty() {
        return resolved;
    }

    if let Some(def_id) = default_target_member_id {
        if def_id.eq_ignore_ascii_case("@all") || def_id.eq_ignore_ascii_case("all") {
            for m in members {
                push_unique(&mut resolved, m);
            }
            return resolved;
        }
        if let Some(found) = find_spec(members, def_id) {
            push_unique(&mut resolved, found);
            return resolved;
        }
    }
    if let Some(lead) = members.iter().find(|m| m.is_lead) {
        push_unique(&mut resolved, lead);
        return resolved;
    }
    push_unique(&mut resolved, &members[0]);
    resolved
}

pub(super) fn find_spec<'a>(
    members: &'a [RoomMemberSpec],
    id_or_handle: &str,
) -> Option<&'a RoomMemberSpec> {
    let trimmed = id_or_handle.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = members.iter().find(|m| m.id == trimmed) {
        return Some(exact);
    }
    let norm = trimmed.strip_prefix('@').unwrap_or(trimmed).trim();
    if norm.is_empty() {
        return None;
    }
    members
        .iter()
        .find(|m| m.handle.trim_start_matches('@').eq_ignore_ascii_case(norm))
}

pub(super) async fn lookup_slot(
    shared: &Arc<RoomShared>,
    id_or_handle: &str,
) -> Option<Arc<MemberSlot>> {
    let trimmed = id_or_handle.trim();
    if trimmed.is_empty() {
        return None;
    }
    let members = shared.members.lock().await;
    if let Some(slot) = members.get(trimmed) {
        return Some(Arc::clone(slot));
    }
    let norm = trimmed.strip_prefix('@').unwrap_or(trimmed).trim();
    members
        .values()
        .find(|slot| {
            slot.spec_snapshot()
                .handle
                .trim_start_matches('@')
                .eq_ignore_ascii_case(norm)
        })
        .cloned()
}

pub(super) struct RoomDispatcherImpl {
    shared: Arc<RoomShared>,
}

impl RoomDispatcherImpl {
    pub(super) fn new(shared: Arc<RoomShared>) -> Self {
        Self { shared }
    }
}

#[async_trait]
impl RoomMemberDispatcher for RoomDispatcherImpl {
    fn has_member(&self, handle_or_role: &str) -> bool {
        let norm = handle_or_role.trim().strip_prefix('@').unwrap_or(handle_or_role.trim()).trim();
        if norm.is_empty() {
            return false;
        }
        let specs = self
            .shared
            .members_index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        specs.iter().any(|m| {
            !m.is_lead
                && (m.id == norm
                    || m.handle.trim_start_matches('@').eq_ignore_ascii_case(norm))
        })
    }

    fn members_summary(&self) -> String {
        let specs = self
            .shared
            .members_index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut lines = Vec::new();
        for m in specs.iter().filter(|m| !m.is_lead) {
            let ro = if m.read_only { ", read_only" } else { "" };
            let role_hint = m
                .role_prompt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let clip: String = s.chars().take(120).collect();
                    format!(" — {clip}")
                })
                .unwrap_or_default();
            lines.push(format!(
                "- @{} ({}, executor={}{ro}){role_hint}",
                m.handle.trim_start_matches('@'),
                m.display_name,
                m.executor
            ));
        }
        lines.join("\n")
    }

    async fn dispatch_member(
        &self,
        handle: &str,
        req: &SubagentRequest,
        force_read_only: bool,
        cancel: CancellationToken,
    ) -> CoreResult<SubagentOutcome> {
        let Some(slot) = lookup_slot(&self.shared, handle).await else {
            return Err(CoreError::NotFound(format!(
                "room member '@{handle}' not found"
            )));
        };
        if slot.spec_snapshot().is_lead {
            return Err(CoreError::InvalidState(
                "lead member cannot dispatch to itself".to_owned(),
            ));
        }

        let isolation = match req.isolation {
            SubagentIsolation::Shared => RoomTaskIsolation::Shared,
            SubagentIsolation::Worktree => RoomTaskIsolation::Worktree,
        };
        let mut task_parts = vec![req.task.clone()];
        if !req.target_files.is_empty() {
            task_parts.push(format!("Target files: {}", req.target_files.join(", ")));
        }
        if let Some(notes) = req
            .context_notes
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            task_parts.push(format!("Context notes:\n{notes}"));
        }
        let task_prompt = task_parts.join("\n\n");
        let task_label: String = req.task.chars().take(48).collect();
        let request_id = format!("lead-dispatch-{}", self.shared.next_turn_id(handle));
        let prior_seq = self.shared.feed.lock().await.latest_seq();

        let outcome = run_member_turn(
            &self.shared,
            &slot,
            task_prompt,
            request_id,
            isolation,
            Some(task_label),
            prior_seq,
            prior_seq,
            false,
            force_read_only,
            Some(cancel),
        )
        .await;

        if let Some(err) = outcome.error {
            return Err(CoreError::plugin("m11_multi_agent_orchestrator", err));
        }
        let mut summary = outcome.final_text;
        if let Some(wt) = &outcome.task_worktree {
            if !summary.is_empty() {
                summary.push_str("\n\n");
            }
            summary.push_str(&format!("[worktree: {} @ {}]", wt.branch, wt.path));
        }
        Ok(SubagentOutcome {
            summary,
            evidence_event_ids: Vec::new(),
            file_line_refs: Vec::new(),
            used_steps: outcome.steps,
            used_tokens: outcome.tokens_in.saturating_add(outcome.tokens_out),
            serialized_due_to_429: false,
            aborted: outcome.cancelled,
            subagent_id: None,
            effective_model_tier: req.model_tier,
            frontier_slot_busy: false,
            branch_group_id: req.branch_group_id.clone(),
        })
    }

    async fn steer_member(
        &self,
        handle: &str,
        message: Option<&str>,
        cancel: bool,
    ) -> CoreResult<bool> {
        let Some(slot) = lookup_slot(&self.shared, handle).await else {
            return Ok(false);
        };
        if cancel {
            let member_id = slot.spec_snapshot().id;
            self.shared.drop_pending_approvals_for_member(&member_id);
            return Ok(slot.signal_cancel());
        }
        if let Some(msg) = message {
            return slot
                .send_steering(msg, None, false, &self.shared.redactor)
                .await
                .map(|delivery| delivery != SteerDelivery::MemberIdle)
                .map_err(|e| CoreError::InvalidState(e.to_string()));
        }
        Ok(false)
    }

    async fn manage_member_memory(
        &self,
        handle: &str,
        req: &RoomMemberMemoryRequest,
        cancel: CancellationToken,
    ) -> CoreResult<RoomMemberMemoryOutcome> {
        super::member_memory::manage_room_member_memory_slot(&self.shared, handle, req, cancel)
            .await
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_room_send(
    shared: &Arc<RoomShared>,
    active_tasks: &mut Vec<JoinHandle<()>>,
    request_id: String,
    prompt: String,
    target_member_ids: Vec<String>,
    isolation: RoomTaskIsolation,
    task_label: Option<String>,
    private: bool,
) -> Result<()> {
    active_tasks.retain(|h| !h.is_finished());

    let trimmed_prompt = prompt.trim();
    if trimmed_prompt.is_empty() {
        shared.output.emit(&LocalSessionOutput::LocalNotice {
            message: "Room prompt is empty.".to_owned(),
        })?;
        return Ok(());
    }

    let roster_snapshot = shared.roster_snapshot().await;
    let default_target = shared.default_target_member_id.lock().await.clone();
    if !target_member_ids.is_empty() {
        let unresolved: Vec<&str> = target_member_ids
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|raw| {
                !raw.is_empty()
                    && !raw.eq_ignore_ascii_case("@all")
                    && !raw.eq_ignore_ascii_case("all")
                    && find_spec(&roster_snapshot, raw).is_none()
            })
            .collect();
        if !unresolved.is_empty() {
            let _ = shared.output.emit(&LocalSessionOutput::LocalNotice {
                message: format!(
                    "Ignored unknown room target(s): {}",
                    unresolved.join(", ")
                ),
            });
        }
    }
    let targets = resolve_send_targets(
        &roster_snapshot,
        default_target.as_deref(),
        &target_member_ids,
        trimmed_prompt,
    );
    if targets.is_empty() {
        shared.output.emit(&LocalSessionOutput::LocalNotice {
            message: "No matching room members available to receive message.".to_owned(),
        })?;
        return Ok(());
    }

    let (prior_seq, advance_seq_to) = if private {
        let seq = shared.feed.lock().await.latest_seq();
        (seq, seq)
    } else {
        let target_handles: Vec<String> = targets.iter().map(|m| m.handle.clone()).collect();
        let (prior, user_entry) = {
            let mut feed = shared.feed.lock().await;
            let prior = feed.latest_seq();
            let entry = feed.append_with_request_id(
                RoomFeedKind::User,
                None,
                None,
                target_handles,
                shared.redactor.redact_str(trimmed_prompt),
                None,
                Some(request_id.clone()),
            )?;
            (prior, entry)
        };
        let user_seq = user_entry.seq;
        shared
            .output
            .emit(&LocalSessionOutput::RoomFeedAppended { entry: user_entry })?;
        (prior, user_seq)
    };

    let target_slots: Vec<Arc<MemberSlot>> = {
        let map = shared.members.lock().await;
        targets
            .iter()
            .filter_map(|spec| map.get(&spec.id).cloned())
            .collect()
    };

    for slot in target_slots {
        let shared_clone = Arc::clone(shared);
        let prompt_clone = if private {
            format!(
                "[Private direct message from user — only you see this message; reply privately without assuming other room members can see it]\n\n{trimmed_prompt}"
            )
        } else {
            trimmed_prompt.to_owned()
        };
        let req_id_clone = request_id.clone();
        let label_clone = task_label.clone();
        let handle = tokio::spawn(async move {
            let _ = run_member_turn(
                &shared_clone,
                &slot,
                prompt_clone,
                req_id_clone,
                isolation,
                label_clone,
                prior_seq,
                advance_seq_to,
                private,
                false,
                None,
            )
            .await;
        });
        active_tasks.push(handle);
    }
    Ok(())
}

pub(super) async fn handle_room_steer(
    shared: &Arc<RoomShared>,
    active_tasks: &mut Vec<JoinHandle<()>>,
    member_id: String,
    prompt: String,
    request_id: Option<String>,
    private: bool,
) -> Result<()> {
    active_tasks.retain(|h| !h.is_finished());
    let trimmed_prompt = prompt.trim();
    if trimmed_prompt.is_empty() {
        return Ok(());
    }
    let Some(slot) = lookup_slot(shared, &member_id).await else {
        shared.output.emit(&LocalSessionOutput::LocalNotice {
            message: format!("Cannot steer unknown room member '{member_id}'."),
        })?;
        return Ok(());
    };
    let spec = slot.spec_snapshot();

    // Record public composer steers once per `request_id` in `room_feed.jsonl` so sibling
    // members see them in `<room_delta>` and rewind anchors 1:1 to `UserMessage::id`.
    let (prior_seq, advance_seq_to) = if private {
        let seq = shared.feed.lock().await.latest_seq();
        (seq, seq)
    } else {
        let mut feed = shared.feed.lock().await;
        if let Some(req_id) = request_id.as_deref()
            && let Some(existing_seq) = feed.seq_for_request_id(req_id)
        {
            (existing_seq.saturating_sub(1), existing_seq)
        } else {
            let prior = feed.latest_seq();
            let entry = feed.append_with_request_id(
                RoomFeedKind::User,
                None,
                None,
                vec![spec.handle.clone()],
                shared.redactor.redact_str(trimmed_prompt),
                None,
                request_id.clone(),
            )?;
            let user_seq = entry.seq;
            drop(feed);
            shared
                .output
                .emit(&LocalSessionOutput::RoomFeedAppended { entry })?;
            (prior, user_seq)
        }
    };

    // When steering a live member on the public channel, prepend any unseen `<room_delta>`
    // entries up to `prior_seq` so advancing `last_seen_seq` to `advance_seq_to` never skips
    // sibling replies posted since this member's turn began.
    let steer_payload = if !private {
        let last_seen = slot.last_seen_seq.load(std::sync::atomic::Ordering::SeqCst);
        let bb_summary = shared.blackboard_summary_for_delta().await;
        let unseen_delta = {
            let feed = shared.feed.lock().await;
            feed.build_room_delta_up_to(
                last_seen,
                prior_seq,
                Some(&spec.id),
                DEFAULT_DELTA_MAX_ENTRIES,
                DEFAULT_DELTA_MAX_CHARS,
                bb_summary.as_deref(),
            )
        };
        match unseen_delta {
            Some(delta) => format!("{delta}\n\n{trimmed_prompt}"),
            None => trimmed_prompt.to_owned(),
        }
    } else {
        trimmed_prompt.to_owned()
    };

    match slot
        .send_steering(&steer_payload, request_id.clone(), private, &shared.redactor)
        .await?
    {
        SteerDelivery::DeliveredLive | SteerDelivery::QueuedForActiveTurn => {
            if !private {
                slot.last_seen_seq
                    .fetch_max(advance_seq_to, std::sync::atomic::Ordering::SeqCst);
            }
        }
        SteerDelivery::MemberIdle => {
            // Never silently drop a steer when the member finished right before `RoomSteer`
            // arrived: immediately dispatch a real turn so the agent processes and replies to it.
            let shared_clone = Arc::clone(shared);
            let prompt_clone = if private {
                format!(
                    "[Private direct message from user — only you see this message; reply privately without assuming other room members can see it]\n\n{trimmed_prompt}"
                )
            } else {
                trimmed_prompt.to_owned()
            };
            let req_id_clone = request_id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("steer-{}", shared.next_turn_id(&spec.handle)));
            let handle = tokio::spawn(async move {
                let _ = run_member_turn(
                    &shared_clone,
                    &slot,
                    prompt_clone,
                    req_id_clone,
                    RoomTaskIsolation::Shared,
                    None,
                    prior_seq,
                    advance_seq_to,
                    private,
                    false,
                    None,
                )
                .await;
            });
            active_tasks.push(handle);
        }
    }
    Ok(())
}

pub(super) async fn handle_room_cancel(shared: &Arc<RoomShared>, member_id: String) -> Result<()> {
    if let Some(slot) = lookup_slot(shared, &member_id).await {
        let id = slot.spec_snapshot().id;
        shared.drop_pending_approvals_for_member(&id);
        let _ = slot.signal_cancel();
    } else {
        shared.drop_pending_approvals_for_member(&member_id);
    }
    Ok(())
}

pub(super) async fn handle_room_upsert(
    shared: &Arc<RoomShared>,
    member: RoomMemberSpec,
) -> Result<()> {
    let member_id = member.id.clone();
    let handle = member.handle.clone();
    let emit_idle = {
        let mut map = shared.members.lock().await;
        let mut order = shared.member_order.lock().await;
        if let Some(existing) = map.get(&member_id) {
            existing.update_spec(member);
            !existing.is_turn_in_flight()
        } else {
            map.insert(member_id.clone(), Arc::new(MemberSlot::new(member)));
            order.push(member_id.clone());
            true
        }
    };
    shared.sync_members_index().await;
    if emit_idle {
        shared.output.emit(&LocalSessionOutput::RoomMemberStatus {
            member_id,
            handle,
            state: RoomMemberState::Idle,
            active_tool: None,
            turn_id: None,
        })?;
    }
    Ok(())
}

pub(super) async fn handle_room_remove(
    shared: &Arc<RoomShared>,
    active_tasks: &mut Vec<JoinHandle<()>>,
    member_id: String,
) -> Result<()> {
    shared.drop_pending_approvals_for_member(&member_id);
    let removed = {
        let mut map = shared.members.lock().await;
        let mut order = shared.member_order.lock().await;
        order.retain(|id| id != &member_id);
        map.remove(&member_id)
    };
    {
        let mut def = shared.default_target_member_id.lock().await;
        if def.as_deref() == Some(member_id.as_str()) {
            *def = None;
        }
    }
    shared.sync_members_index().await;
    if let Some(slot) = removed {
        let id = slot.spec_snapshot().id;
        shared.drop_pending_approvals_for_member(&id);
        let handle = tokio::spawn(async move {
            shutdown_slot_runtime(&slot).await;
        });
        active_tasks.push(handle);
    }
    Ok(())
}

pub(super) async fn handle_room_reset(shared: &Arc<RoomShared>, member_id: String) -> Result<()> {
    let Some(slot) = lookup_slot(shared, &member_id).await else {
        shared.output.emit(&LocalSessionOutput::LocalNotice {
            message: format!("Cannot reset unknown room member '{member_id}'."),
        })?;
        return Ok(());
    };
    reset_slot_state(shared, &slot).await
}
