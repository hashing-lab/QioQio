//! Tools exposing bidirectional M11 subagent communication:
//! - `message_leader` (mounted inside native subagents when `subagent_to_leader_messaging` is on)
//! - `steer_subagent` (mounted on the leader when `leader_to_subagent_steering` is on)
//! - `wait_subagent` (mounted on the leader to collect background subagent results / messages)

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{CoreError, CoreResult, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use super::comm::{
    SubagentCommHub, SubagentLifecycleEventKind, SubagentMessageKind, SubagentStatus,
    WaitSubagentResult,
};
use super::types::{
    RoomDispatcherSlot, RoomMemberDispatcher, RoomMemberMemoryAction, RoomMemberMemoryRequest,
};

/// Upper bound on `wait_subagent(timeout_secs=...)` to let leaders sleep cleanly through
/// long-running background work while still waking immediately on completions or messages.
const MAX_WAIT_SUBAGENT_TIMEOUT_SECS: u64 = 600;

/// Maximum number of trailing `evidence_event_ids` retained per subagent outcome in the
/// LLM-facing `wait_subagent` payload (full event logs remain persisted on disk).
const MAX_WAIT_TOOL_EVIDENCE_IDS: usize = 3;

/// Compacts a [`WaitSubagentResult`] for LLM consumption without mutating hub state:
/// - Drops noisy per-call `ToolCall` lifecycle heartbeats (`tool_calls`/`last_tool`/
///   `last_event_age_secs` are already summarized on each snapshot, and `latest_seq` stays exact).
/// - When monitoring all subagents incrementally (`target.is_none()` and `after_seq.is_some()`
///   without a ring reset), omits historical terminal subagents that already settled at or before
///   `after_seq` (unless they delivered a fresh message in this call).
/// - Sorts active (`Running`) subagents ahead of terminal ones so live workers stay at the top.
/// - Caps `outcome.evidence_event_ids` to at most [`MAX_WAIT_TOOL_EVIDENCE_IDS`] trailing entries.
fn compact_wait_result_for_tool(
    res: &mut WaitSubagentResult,
    target: Option<&str>,
    after_seq: Option<u64>,
    comm_hub: Option<&SubagentCommHub>,
) {
    res.events
        .retain(|e| e.kind != SubagentLifecycleEventKind::ToolCall);

    let normalized_target = target.map(str::trim).filter(|s| !s.is_empty());
    let msg_senders: HashSet<&str> = res
        .messages
        .iter()
        .map(|m| m.from_subagent_id.as_str())
        .collect();
    if normalized_target.is_none()
        && !res.events_reset
        && let Some(cursor) = after_seq
    {
        let before = res.subagents.len();
        res.subagents.retain(|s| {
            let is_stale_historical = s.status.is_terminal()
                && s.completed_seq.is_some_and(|seq| seq <= cursor)
                && !msg_senders.contains(s.subagent_id.as_str());
            !is_stale_historical
        });
        res.omitted_historical_subagents = before.saturating_sub(res.subagents.len());
    }

    res.subagents.sort_by_key(|s| match s.status {
        SubagentStatus::Running => 0u8,
        SubagentStatus::Completed | SubagentStatus::Failed | SubagentStatus::Aborted => 1u8,
    });

    for snap in &mut res.subagents {
        let first_delivery = if snap.status.is_terminal()
            && let Some(cseq) = snap.completed_seq
            && let Some(hub) = comm_hub
        {
            Some(hub.mark_terminal_summary_delivered(&snap.subagent_id, cseq))
        } else {
            None
        };
        if let Some(outcome) = snap.outcome.as_mut() {
            if outcome.evidence_event_ids.len() > MAX_WAIT_TOOL_EVIDENCE_IDS {
                let drain_len = outcome.evidence_event_ids.len() - MAX_WAIT_TOOL_EVIDENCE_IDS;
                outcome.evidence_event_ids.drain(..drain_len);
            }
            // Even if the leader omits `after_seq`, deliver each terminal completion's full
            // `outcome.summary` ONCE, then fold subsequent repeat echoes of that exact same
            // `(subagent_id, completed_seq)` to a compact stub unless targeted directly or
            // accompanied by a fresh message.
            if first_delivery == Some(false)
                && normalized_target.is_none()
                && !msg_senders.contains(snap.subagent_id.as_str())
                && outcome.summary.chars().count() > 240
            {
                let first_line = outcome
                    .summary
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .trim();
                let head: String = first_line.chars().take(120).collect();
                outcome.summary = format!(
                    "[already reported in prior wait_subagent; pass subagent_id='{}' to re-read full summary] {}",
                    snap.subagent_id, head
                );
            }
        }
    }
}

/// Tool mounted exclusively inside native subagents to proactively message the leader.
pub(crate) struct MessageLeaderTool {
    pub(crate) comm_hub: Arc<SubagentCommHub>,
    pub(crate) subagent_id: String,
    pub(crate) role: String,
}

#[async_trait]
impl Tool for MessageLeaderTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "kind": {
                    "type": "string",
                    "enum": ["progress", "question", "finding", "alert"],
                    "default": "progress",
                    "description": "Message category: progress update, question for leader, verified finding, or urgent alert."
                },
                "message": {
                    "type": "string",
                    "description": "Concise message to deliver proactively to the leader session."
                }
            }),
        );
        s.insert("required".to_owned(), json!(["message"]));
        ToolSpec::new(
            "message_leader",
            "Proactively send a progress update, finding, question, or alert back to the leader session while still running.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["subagent".to_owned(), "communication".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("message_leader", "missing required string 'message'"))?;
        let kind = args
            .get("kind")
            .and_then(Value::as_str)
            .map(SubagentMessageKind::parse)
            .unwrap_or_default();
        let delivered = self
            .comm_hub
            .send_to_leader(&self.subagent_id, &self.role, kind, message)
            .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&delivered)?)
            .with_metadata("message_id", json!(delivered.id))
            .with_metadata("kind", json!(delivered.kind)))
    }
}

/// Tool exposed to the leader to send mid-flight steering messages to a running subagent
/// (live steering queue for Native; hard steering cancel+re-prompt on persistent session for ACP).
pub(crate) struct SteerSubagentTool {
    pub(crate) comm_hub: Arc<SubagentCommHub>,
    pub(crate) room_dispatcher: Option<Arc<dyn RoomMemberDispatcher>>,
    pub(crate) room_dispatcher_slot: Option<RoomDispatcherSlot>,
}

impl SteerSubagentTool {
    fn active_room_dispatcher(&self) -> Option<Arc<dyn RoomMemberDispatcher>> {
        self.room_dispatcher_slot
            .as_ref()
            .and_then(|slot| slot.read().ok().and_then(|g| g.clone()))
            .or_else(|| self.room_dispatcher.clone())
    }

    fn resolve_room_handle(
        &self,
        disp: &dyn RoomMemberDispatcher,
        target: &str,
    ) -> Option<String> {
        let trimmed = target.trim();
        let stripped = trimmed.strip_prefix('@').unwrap_or(trimmed).trim();
        if !stripped.is_empty() && disp.has_member(stripped) {
            return Some(stripped.to_owned());
        }
        self.comm_hub
            .snapshot(Some(trimmed))
            .into_iter()
            .find(|snap| snap.executor == "room_member" && disp.has_member(&snap.role))
            .map(|snap| snap.role)
    }
}

#[async_trait]
impl Tool for SteerSubagentTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "cancel": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, immediately abort the running subagent. Before closing a worker with active background work, first send a non-cancel handoff steering directive (cancel=false) asking it to report current state, live scripts/sessions, and handoff details, then wait briefly for its report."
                },
                "message": {
                    "type": "string",
                    "description": "Mid-flight steering directive or answer to deliver to the running subagent (optional when cancel=true)."
                },
                "target": {
                    "type": "string",
                    "description": "Running subagent_id (e.g. 'sub-hunter-1') or active roster role name."
                }
            }),
        );
        s.insert("required".to_owned(), json!(["target"]));
        ToolSpec::new(
            "steer_subagent",
            "Send a mid-flight steering directive to a running subagent, or cancel/abort it when cancel=true.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["subagent".to_owned(), "communication".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let target = args
            .get("target")
            .and_then(Value::as_str)
            .ok_or_else(|| CoreError::tool("steer_subagent", "missing required string 'target'"))?;
        let cancel = args.get("cancel").and_then(Value::as_bool).unwrap_or(false);
        let message_opt = args
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if !cancel && message_opt.is_none() {
            return Err(CoreError::tool(
                "steer_subagent",
                "missing required string 'message'",
            ));
        }

        if let Some(disp) = self.active_room_dispatcher()
            && let Some(handle) = self.resolve_room_handle(disp.as_ref(), target)
        {
            let trimmed_target = target.trim();
            let running_for_role: Vec<_> = self
                .comm_hub
                .snapshot(None)
                .into_iter()
                .filter(|s| {
                    s.executor == "room_member"
                        && !s.status.is_terminal()
                        && s.role.eq_ignore_ascii_case(&handle)
                })
                .collect();
            let exact_bg_match = running_for_role
                .iter()
                .find(|s| s.subagent_id.eq_ignore_ascii_case(trimmed_target));

            if cancel {
                if let Some(bg) = exact_bg_match {
                    let is_oldest_for_role = running_for_role
                        .iter()
                        .min_by_key(|s| {
                            let sid = s.subagent_id.as_str();
                            let num = sid
                                .rsplit('-')
                                .next()
                                .and_then(|p| p.parse::<u64>().ok())
                                .unwrap_or(u64::MAX);
                            (num, sid)
                        })
                        .is_none_or(|first| first.subagent_id == bg.subagent_id);
                    let hub_cancelled = self.comm_hub.cancel_subagent(&bg.subagent_id).is_some();
                    // Only signal the live member slot when cancelling the oldest/sole running
                    // dispatch for this member; queued follow-up dispatches cancel solely via
                    // their per-task CancellationToken without killing the active sibling task.
                    let slot_cancelled = if is_oldest_for_role {
                        disp.steer_member(&handle, message_opt, true).await?
                    } else {
                        false
                    };
                    if hub_cancelled || slot_cancelled {
                        let payload = json!({
                            "subagent_id": bg.subagent_id,
                            "role": handle,
                            "cancelled": true,
                            "mode": "room_member_cancelled",
                            "reason": message_opt,
                        });
                        return Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
                            .with_metadata("subagent_id", json!(bg.subagent_id))
                            .with_metadata("cancelled", json!(true))
                            .with_metadata("mode", json!("room_member_cancelled")));
                    }
                }
                let mut any_cancelled = disp.steer_member(&handle, message_opt, true).await?;
                for bg in &running_for_role {
                    if self.comm_hub.cancel_subagent(&bg.subagent_id).is_some() {
                        any_cancelled = true;
                    }
                }
                if any_cancelled {
                    let payload = json!({
                        "subagent_id": handle,
                        "cancelled": true,
                        "mode": "room_member_cancelled",
                        "reason": message_opt,
                    });
                    return Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
                        .with_metadata("subagent_id", json!(handle))
                        .with_metadata("cancelled", json!(true))
                        .with_metadata("mode", json!("room_member_cancelled")));
                }
                return Err(CoreError::NotFound(format!(
                    "room member '@{handle}' is not currently running"
                )));
            }

            if disp.steer_member(&handle, message_opt, false).await? {
                let payload = json!({
                    "subagent_id": handle,
                    "role": handle,
                    "mode": "room_member_steering",
                });
                return Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
                    .with_metadata("subagent_id", json!(handle))
                    .with_metadata("mode", json!("room_member_steering")));
            }
            return Err(CoreError::NotFound(format!(
                "room member '@{handle}' is not currently running"
            )));
        }

        if cancel {
            let Some(cancelled_id) = self.comm_hub.cancel_subagent(target) else {
                return Err(CoreError::NotFound(format!(
                    "no running subagent matching '{target}'"
                )));
            };
            let payload = json!({
                "subagent_id": cancelled_id,
                "cancelled": true,
                "mode": "cancelled",
                "reason": message_opt,
            });
            return Ok(ToolOutput::ok(serde_json::to_string_pretty(&payload)?)
                .with_metadata("subagent_id", json!(cancelled_id))
                .with_metadata("cancelled", json!(true))
                .with_metadata("mode", json!("cancelled")));
        }
        let message = message_opt.ok_or_else(|| {
            CoreError::tool("steer_subagent", "missing required string 'message'")
        })?;
        let res = self
            .comm_hub
            .steer_subagent(target, message, "leader")
            .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?)
            .with_metadata("subagent_id", json!(res.subagent_id))
            .with_metadata("mode", json!(res.mode)))
    }
}

/// Tool exposed to the leader to wait for background subagent completion or incoming messages.
pub(crate) struct WaitSubagentTool {
    pub(crate) comm_hub: Arc<SubagentCommHub>,
}

#[async_trait]
impl Tool for WaitSubagentTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "subagent_id": {
                    "type": "string",
                    "description": "Optional subagent_id or role to wait on; MUST be omitted when wait_any=true so sibling completions are never missed."
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 600,
                    "default": 60,
                    "description": "Maximum seconds to wait before returning current status and messages (wakes immediately on completion/message when wait_any or wake_on_message is enabled; 300-600 is recommended for long background tasks)."
                },
                "wake_on_message": {
                    "type": "boolean",
                    "default": true,
                    "description": "When true, return immediately if a running subagent sends a proactive message to the leader."
                },
                "wait_any": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, wake up as soon as ANY active subagent reaches a terminal state instead of waiting for all. Cannot be combined with subagent_id (omit subagent_id whenever wait_any=true)."
                },
                "after_seq": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Optional monotonic lifecycle event cursor; returns incremental events after this sequence with latest_seq and events_reset."
                }
            }),
        );
        ToolSpec::new(
            "wait_subagent",
            "Wait for one or all background subagents to complete or deliver a proactive message to the leader.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["subagent".to_owned(), "communication".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let target = args
            .get("subagent_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_timeout_secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(60)
            .clamp(1, MAX_WAIT_SUBAGENT_TIMEOUT_SECS);
        let timeout_secs = self
            .comm_hub
            .max_wait_timeout_secs()
            .map_or(raw_timeout_secs, |cap| raw_timeout_secs.min(cap.max(1)));
        let wake_on_message = args
            .get("wake_on_message")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let wait_any = args
            .get("wait_any")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if wait_any && target.is_some() {
            return Err(CoreError::tool(
                "wait_subagent",
                "invalid arguments: wait_any=true cannot be combined with subagent_id; omit subagent_id to wake on any active subagent completion, or omit/disable wait_any to wait for one specific subagent",
            ));
        }
        let after_seq = args.get("after_seq").and_then(Value::as_u64);
        let wait_fut = self.comm_hub.wait_for_with_options(
            target,
            Duration::from_secs(timeout_secs),
            wake_on_message,
            wait_any,
            after_seq,
        );
        let parent_steer_signal = self.comm_hub.parent_steer_signal();
        let cancel_rx = ctx.cancel.clone();
        let mut res = tokio::select! {
            biased;
            _ = async {
                if let Some(mut rx) = cancel_rx {
                    if *rx.borrow() {
                        return;
                    }
                    let _ = rx.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => return Err(CoreError::Cancelled),
            _ = async {
                if let Some((notify, pending)) = parent_steer_signal {
                    let mut notified = std::pin::pin!(notify.notified());
                    // Register before reading atomic pending counter so a preemptive leader steer
                    // arriving just before `wait_subagent` cannot be lost.
                    notified.as_mut().enable();
                    if pending.load(std::sync::atomic::Ordering::Acquire) > 0 {
                        return;
                    }
                    notified.await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                // Parent session received a preemptive leader steering directive (e.g., Commander
                // soft_steer / HANDOFF REQUEST / wrap-up nudge): wake immediately with a snapshot.
                self.comm_hub
                    .wait_for_with_options(
                        target,
                        Duration::from_millis(1),
                        wake_on_message,
                        wait_any,
                        after_seq,
                    )
                    .await?
            }
            waited = wait_fut => waited?,
        };
        compact_wait_result_for_tool(&mut res, target, after_seq, Some(self.comm_hub.as_ref()));
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?)
            .with_metadata("completed", json!(res.completed))
            .with_metadata("any_completed", json!(res.any_completed))
            .with_metadata("timed_out", json!(res.timed_out))
            .with_metadata("message_count", json!(res.messages.len()))
            .with_metadata("latest_seq", json!(res.latest_seq))
            .with_metadata("events_reset", json!(res.events_reset))
            .with_metadata(
                "omitted_historical_subagents",
                json!(res.omitted_historical_subagents),
            ))
    }
}

/// Room Lead tool to inspect, compact, rewrite, clear, or open a fresh session for a named
/// persistent Multi-Agent Room member (works across both Native and external ACP members).
pub(crate) struct ManageRoomMemberMemoryTool {
    pub(crate) room_dispatcher: Option<Arc<dyn RoomMemberDispatcher>>,
    pub(crate) room_dispatcher_slot: Option<RoomDispatcherSlot>,
}

/// Constructs the `manage_room_member_memory` tool bound to a live [`RoomMemberDispatcher`].
pub fn new_manage_room_member_memory_tool(
    room_dispatcher: Option<Arc<dyn RoomMemberDispatcher>>,
    room_dispatcher_slot: Option<RoomDispatcherSlot>,
) -> Arc<dyn Tool> {
    Arc::new(ManageRoomMemberMemoryTool {
        room_dispatcher,
        room_dispatcher_slot,
    })
}

impl ManageRoomMemberMemoryTool {
    fn active_room_dispatcher(&self) -> Option<Arc<dyn RoomMemberDispatcher>> {
        self.room_dispatcher_slot
            .as_ref()
            .and_then(|slot| slot.read().ok().and_then(|g| g.clone()))
            .or_else(|| self.room_dispatcher.clone())
    }
}

#[async_trait]
impl Tool for ManageRoomMemberMemoryTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "action": {
                    "type": "string",
                    "enum": ["inspect", "compact", "rewrite", "clear", "new_session"],
                    "description": "Memory/session operation: 'inspect' reads current message count, estimated tokens, and recent previews; 'compact' compresses older history into a checkpoint while optionally keeping recent turns; 'rewrite' replaces the member's active memory with curated 'memory' text; 'clear' resets active context to empty (preserving audit log) and drops warm runtime state; 'new_session' archives the old member session directory and starts a brand-new isolated session (optionally seeded with 'memory')."
                },
                "force": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true and the target member is currently running a turn, cancel its active turn before applying a mutating action. Defaults to false (fails closed while busy)."
                },
                "keep_recent": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Optional number of trailing active messages to preserve during 'compact' (default 4) or 'rewrite' (default 0)."
                },
                "member": {
                    "type": "string",
                    "description": "Target non-lead room member handle (e.g. 'reviewer', '@coder') or member ID."
                },
                "memory": {
                    "type": "string",
                    "description": "Required for action='rewrite'; optional custom summary for action='compact' or initial briefing for action='new_session'."
                },
                "replay_room_history": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, resets the member's room delta watermark to 0 so historical public room messages replay on its next turn. Defaults to false (advances watermark to latest seq for a clean start)."
                },
                "target_tokens": {
                    "type": "integer",
                    "minimum": 256,
                    "description": "Optional target token budget hint when action='compact'."
                }
            }),
        );
        s.insert("required".to_owned(), json!(["member", "action"]));
        ToolSpec::new(
            "manage_room_member_memory",
            "Room Lead control to inspect, compact, rewrite, clear, or open a fresh session for a named room member (Native or ACP).",
            s,
        )
        .with_read_only(false)
        .with_tags(vec![
            "subagent".to_owned(),
            "room".to_owned(),
            "memory".to_owned(),
        ])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let member = args
            .get("member")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::tool(
                    "manage_room_member_memory",
                    "missing required string 'member'",
                )
            })?;
        let action_raw = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::tool(
                    "manage_room_member_memory",
                    "missing required string 'action'",
                )
            })?;
        let action = RoomMemberMemoryAction::parse(action_raw).ok_or_else(|| {
            CoreError::tool(
                "manage_room_member_memory",
                format!(
                    "unsupported action '{action_raw}' (expected one of: inspect, compact, rewrite, clear, new_session)"
                ),
            )
        })?;
        let memory = args
            .get("memory")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if action == RoomMemberMemoryAction::Rewrite && memory.is_none() {
            return Err(CoreError::tool(
                "manage_room_member_memory",
                "action='rewrite' requires non-empty string 'memory'",
            ));
        }
        let keep_recent = args
            .get("keep_recent")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let target_tokens = args
            .get("target_tokens")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
        let replay_room_history = args
            .get("replay_room_history")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let disp = self.active_room_dispatcher().ok_or_else(|| {
            CoreError::tool(
                "manage_room_member_memory",
                "manage_room_member_memory is only available to the Lead inside an active Multi-Agent Room",
            )
        })?;
        let req = RoomMemberMemoryRequest {
            action,
            memory,
            keep_recent,
            target_tokens,
            force,
            replay_room_history,
        };
        let cancel_bridge = super::types::ScopedCancelBridge::from_watch(ctx.cancel.clone());
        let outcome = disp
            .manage_member_memory(member, &req, cancel_bridge.token())
            .await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&outcome)?)
            .with_metadata("member_id", json!(outcome.member_id))
            .with_metadata("handle", json!(outcome.handle))
            .with_metadata("action", json!(outcome.action.as_str()))
            .with_metadata("applied", json!(outcome.applied))
            .with_metadata("before_messages", json!(outcome.before_messages))
            .with_metadata("after_messages", json!(outcome.after_messages)))
    }
}
