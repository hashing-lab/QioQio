//! Multi-agent Room mention parsing, roster management, message dispatch, runtime event projection,
//! and task-scoped Git worktree helpers.

mod dispatch;
mod events;
mod mentions;
mod roster;
mod worktrees;

pub use mentions::parse_room_mentions;

use super::*;

/// Result of parsing `@handle` / `@all` mentions from a Room composer prompt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedRoomTargets {
    /// Matched participant IDs in first-mention order (or roster order when `broadcast_all`).
    pub member_ids: Vec<String>,
    /// Normalized handles matching `member_ids` 1:1.
    pub handles: Vec<String>,
    /// True when `@all` (or `@everyone`) was mentioned outside code fences and emails.
    pub broadcast_all: bool,
}

/// Interactive state for the Add/Edit Room Member modal (consumed by Desktop UI in Wave 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomMemberModalState {
    pub thread_id: ThreadId,
    /// `None` when adding a new participant, `Some(member_id)` when editing an existing one.
    pub editing_member_id: Option<String>,
    pub handle: String,
    pub display_name: String,
    pub backend: AgentBackend,
    pub model_id: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub role_prompt: String,
    pub read_only: bool,
    pub is_lead: bool,
    pub error: Option<String>,
}

impl RoomMemberModalState {
    #[must_use]
    pub fn new_member(thread_id: impl Into<ThreadId>) -> Self {
        Self {
            thread_id: thread_id.into(),
            editing_member_id: None,
            handle: String::new(),
            display_name: String::new(),
            backend: AgentBackend::Native,
            model_id: None,
            reasoning_effort: Some(ReasoningEffort::High),
            role_prompt: String::new(),
            read_only: false,
            is_lead: false,
            error: None,
        }
    }

    #[must_use]
    pub fn edit_member(thread_id: impl Into<ThreadId>, member: &RoomParticipant) -> Self {
        Self {
            thread_id: thread_id.into(),
            editing_member_id: Some(member.id.clone()),
            handle: member.handle.clone(),
            display_name: member.display_name.clone(),
            backend: member.backend,
            model_id: member.model_id.clone(),
            reasoning_effort: member.reasoning_effort,
            role_prompt: member.role_prompt.clone().unwrap_or_default(),
            read_only: member.effective_read_only(),
            is_lead: member.is_lead,
            error: None,
        }
    }
}

/// Action returned by [`DesktopStore::prepare_room_message`] telling [`AppState`] whether the
/// message was already delivered over an active Room Host or needs a Room Host spawned first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoomDispatchPlan {
    /// Already sent (`RoomSend` or `RoomSteer`) to an existing live Room Host handle.
    Dispatched,
    /// Caller should lazily spawn `spawn_room_session` and then send this `RoomSend`.
    StartHostAndSend {
        thread_id: ThreadId,
        request_id: String,
        prompt: String,
        target_member_ids: Vec<String>,
        isolation: RoomTaskIsolation,
        task_label: Option<String>,
        private: bool,
    },
}

