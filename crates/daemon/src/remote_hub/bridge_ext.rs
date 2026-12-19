//! Extended wire types for full Desktop-to-Web workspace parity (context chips, plan steps,
//! queued follow-up messages, cross-thread pending approvals, and thread metadata updates).

use serde::{Deserialize, Serialize};

/// Attachment / file / skill context chip attached to a user message or composer draft.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteContextChip {
    pub id: String,
    /// `"file"` | `"skill"` | `"image"` | `"dir"` | `"snippet"`
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub detail: String,
}

/// Individual step inside a [`super::bridge::RemoteTimelineItem::ProposedPlanCard`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePlanStep {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub completed: bool,
}

/// Queued follow-up message waiting to execute once a busy/compacting thread becomes idle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteQueuedMessage {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub chip_count: usize,
    #[serde(default)]
    pub is_scheduled: bool,
}

/// Cross-thread pending approval summary for the global Approvals Drawer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePendingApprovalSummary {
    pub thread_id: String,
    pub thread_title: String,
    pub card_id: String,
    pub high_risk: bool,
    pub tool_name: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub supports_session: bool,
}

/// Queue management action on a thread's deferred follow-up queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteQueueAction {
    Remove,
    SendNow,
    Clear,
}

/// Partial update payload for [`super::bridge::RemoteWorkspaceBridge::update_thread_meta`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThreadMetaUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}
