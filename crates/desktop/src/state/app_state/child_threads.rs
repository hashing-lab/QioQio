//! A view of a delegation, scoped to a parent turn. Session IDs are supplied
//! only by the live host. Never restore a write capability from a work log.
use std::collections::HashSet;

use super::child_transcript::{
    ExternalChildStatus, ExternalChildTranscript, entry_belongs_to_agent,
    load_external_child_transcript_in_dir,
};
use super::*;
use qioqio_daemon::local_session::{ChildDelivery, ChildTranscriptKind};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct ChildKey {
    pub(crate) parent: String,
    pub(crate) turn: String,
    pub(crate) call: String,
}

impl ChildKey {
    pub(crate) fn new(parent: &str, turn: &str, call: &str) -> Self {
        Self {
            parent: parent.into(),
            turn: turn.into(),
            call: call.into(),
        }
    }

    pub(crate) fn entry<'a>(&self, store: &'a DesktopStore) -> Option<&'a WorkLogEntry> {
        store
            .timelines
            .get(&self.parent)?
            .iter()
            .find_map(|item| match item {
                TimelineItem::AssistantTurn { id, work_log, .. } if id == &self.turn => work_log
                    .iter()
                    .find(|e| e.id == self.call && is_delegation(e)),
                _ => None,
            })
    }
}

pub(crate) fn is_delegation(entry: &WorkLogEntry) -> bool {
    entry.kind == ToolKind::SubAgent && !entry.id.trim().is_empty()
}

#[derive(Default)]
pub(crate) struct ChildThreads {
    pub(crate) selected: Option<ChildKey>,
    threads: HashMap<ChildKey, ChildThread>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) enum ChildStatus {
    #[default]
    Log,
    Live,
    ReadOnly,
    Completed,
    Failed,
    Disconnected,
}

impl ChildStatus {
    fn closed(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Disconnected)
    }
}

#[derive(Default)]
pub(crate) struct ChildThread {
    pub(crate) session_id: Option<String>,
    pub(crate) status: ChildStatus,
    pub(crate) events: Vec<ChildEvent>,
    pub(crate) external: Option<ExternalChildTranscript>,
    pub(crate) collapsed_thinking: HashSet<usize>,
    pub(crate) expanded_tools: HashSet<usize>,
    pub(crate) draft: String,
    pub(crate) rejected: bool,
    pending: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ChildEvent {
    Step(u64),
    Prompt {
        text: String,
    },
    Thinking {
        text: String,
        #[serde(default)]
        duration_ms: u64,
    },
    Assistant {
        text: String,
    },
    Tool {
        name: String,
        #[serde(default)]
        target: String,
        #[serde(default)]
        output_preview: String,
        failed: bool,
    },
    Message {
        text: String,
        received: bool,
    },
}

/// The saved projection is not a resumable runtime session. It intentionally
/// omits pending command IDs, drafts, and every live transport capability.
#[derive(Serialize, Deserialize)]
struct ChildConversationView<T> {
    session_id: String,
    status: ChildStatus,
    events: T,
}

impl ChildThread {
    fn projection(&self) -> Option<String> {
        let session_id = self.session_id.clone()?;
        // Bound persisted activity independently of the live timeline. Keeping
        // the latest entries also keeps a just-received note through a restart.
        let view = ChildConversationView {
            session_id,
            status: self.status,
            events: &self.events[self.events.len().saturating_sub(128)..],
        };
        serde_json::to_string(&view).ok()
    }

    fn from_projection(raw: &str) -> Option<Self> {
        let view: ChildConversationView<Vec<ChildEvent>> = serde_json::from_str(raw).ok()?;
        if view.session_id.trim().is_empty() {
            return None;
        }
        let status = if view.status.closed() {
            view.status
        } else {
            ChildStatus::Disconnected
        };
        Some(Self {
            session_id: Some(view.session_id),
            status,
            events: view.events,
            ..Default::default()
        })
    }

    pub(crate) fn is_sending(&self) -> bool {
        self.pending.is_some() && !self.queued()
    }
    fn queued(&self) -> bool {
        self.events.iter().any(|event| {
            matches!(
                event,
                ChildEvent::Message {
                    received: false,
                    ..
                }
            )
        })
    }
    pub(crate) fn accepts_input(&self) -> bool {
        self.status == ChildStatus::Live && self.pending.is_none()
    }

    /// Returns the displayable conversation/thinking timeline: persisted live events when
    /// present, otherwise the read-only external ACP transcript (ZCode / JSONL / fallback).
    pub(crate) fn display_events(&self) -> &[ChildEvent] {
        if !self.events.is_empty() {
            &self.events
        } else if let Some(ext) = &self.external {
            &ext.events
        } else {
            &[]
        }
    }

    pub(crate) fn is_external_running(&self) -> bool {
        self.session_id.is_none()
            && self
                .external
                .as_ref()
                .is_some_and(|e| e.status == Some(ExternalChildStatus::Running))
    }
}

impl ChildThreads {
    pub(crate) fn get(&self, key: &ChildKey) -> Option<&ChildThread> {
        self.threads.get(key)
    }

    pub(super) fn forget(&mut self, parent: &str) {
        self.threads.retain(|k, _| k.parent != parent);
        if self.selected.as_ref().is_some_and(|k| k.parent == parent) {
            self.selected = None;
        }
    }

    fn disconnect(&mut self, parent: &str, turn: &str) -> Vec<ChildKey> {
        let mut changed = Vec::new();
        for (key, child) in &mut self.threads {
            if key.parent == parent
                && key.turn == turn
                && child.session_id.is_some()
                && !child.status.closed()
            {
                child.status = ChildStatus::Disconnected;
                changed.push(key.clone());
            }
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activity(
        &mut self,
        parent: &str,
        turn: &str,
        session: &str,
        name: String,
        target: Option<String>,
        output_preview: Option<String>,
        failed: bool,
    ) -> Option<ChildKey> {
        if let Some((key, child)) = self.threads.iter_mut().find(|(k, c)| {
            k.parent == parent && k.turn == turn && c.session_id.as_deref() == Some(session)
        }) && !child.status.closed()
        {
            child.events.push(ChildEvent::Tool {
                name,
                target: target.unwrap_or_default(),
                output_preview: output_preview.unwrap_or_default(),
                failed,
            });
            return Some(key.clone());
        }
        None
    }

    pub(super) fn transcript(
        &mut self,
        parent: &str,
        turn: &str,
        session: &str,
        kind: ChildTranscriptKind,
        text: String,
    ) -> Option<ChildKey> {
        if text.trim().is_empty() {
            return None;
        }
        if let Some((key, child)) = self.threads.iter_mut().find(|(k, c)| {
            k.parent == parent && k.turn == turn && c.session_id.as_deref() == Some(session)
        }) && !child.status.closed()
        {
            let event = match kind {
                ChildTranscriptKind::Prompt => ChildEvent::Prompt { text },
                ChildTranscriptKind::Thinking => ChildEvent::Thinking {
                    text,
                    duration_ms: 0,
                },
                ChildTranscriptKind::Assistant => ChildEvent::Assistant { text },
            };
            child.events.push(event);
            return Some(key.clone());
        }
        None
    }

    pub(super) fn progress(&mut self, parent: &str, turn: &str, call: &str, step: u64) {
        let child = self
            .threads
            .entry(ChildKey::new(parent, turn, call))
            .or_default();
        if !child.status.closed()
            && !child
                .events
                .iter()
                .any(|e| matches!(e, ChildEvent::Step(n) if *n == step))
        {
            child.events.push(ChildEvent::Step(step));
        }
    }

    fn settle(&mut self, key: &ChildKey, failed: bool) -> bool {
        if let Some(child) = self.threads.get_mut(key)
            && child.session_id.is_some()
            && !child.status.closed()
        {
            child.status = if failed {
                ChildStatus::Failed
            } else {
                ChildStatus::Completed
            };
            true
        } else {
            false
        }
    }

    fn receipt(
        &mut self,
        parent: &str,
        turn: &str,
        session: &str,
        request: &str,
        delivery: ChildDelivery,
    ) -> Option<ChildKey> {
        let (key, child) = self.threads.iter_mut().find(|(k, c)| {
            k.parent == parent
                && k.turn == turn
                && c.session_id.as_deref() == Some(session)
                && c.pending.as_deref() == Some(request)
        })?;
        if child.status.closed() {
            return None;
        }
        match delivery {
            ChildDelivery::Queued if !child.queued() => {
                child.events.push(ChildEvent::Message {
                    text: std::mem::take(&mut child.draft),
                    received: false,
                });
                return Some(key.clone());
            }
            ChildDelivery::Received if child.queued() => {
                if let Some(ChildEvent::Message { received, .. }) = child
                    .events
                    .iter_mut()
                    .rev()
                    .find(|event| matches!(event, ChildEvent::Message { .. }))
                {
                    *received = true;
                }
            }
            ChildDelivery::ReadOnly => child.status = ChildStatus::ReadOnly,
            ChildDelivery::Unavailable => child.status = ChildStatus::Disconnected,
            ChildDelivery::Rejected => child.rejected = true,
            _ => return None,
        }
        child.pending = None;
        Some(key.clone())
    }
}

impl DesktopStore {
    fn persist_child_view(&self, key: &ChildKey) {
        if self.workspace_storage_error.is_some() {
            return;
        }
        if let Some(payload) = self.children.get(key).and_then(ChildThread::projection)
            && let Err(err) =
                self.db
                    .save_child_conversation_view(&key.parent, &key.turn, &key.call, &payload)
        {
            tracing::warn!(%err, "could not save child conversation view");
        }
    }

    pub(super) fn disconnect_children(&mut self, parent: &str, turn: &str) {
        for key in self.children.disconnect(parent, turn) {
            self.persist_child_view(&key);
        }
    }

    pub(super) fn settle_child(&mut self, parent: &str, turn: &str, call: &str, failed: bool) {
        let key = ChildKey::new(parent, turn, call);
        if self.children.settle(&key, failed) {
            self.persist_child_view(&key);
        }
    }

    pub(super) fn record_child_receipt(
        &mut self,
        parent: &str,
        turn: &str,
        session: &str,
        request: &str,
        delivery: ChildDelivery,
    ) {
        if let Some(key) = self
            .children
            .receipt(parent, turn, session, request, delivery)
        {
            self.persist_child_view(&key);
        }
    }

    pub(crate) fn bind_child(&mut self, parent: &str, call: &str, id: String, writable: bool) {
        let Some(handle) = self.local_sessions.get(parent).filter(|h| h.is_turn) else {
            return;
        };
        let key = ChildKey::new(parent, &handle.turn_id, call);
        if id.trim().is_empty()
            || !key
                .entry(self)
                .is_some_and(|e| e.status == ToolStatus::Running)
        {
            return;
        }
        if self
            .children
            .threads
            .iter()
            .any(|(k, c)| k != &key && c.session_id.as_ref() == Some(&id))
        {
            return;
        }
        let child = self.children.threads.entry(key.clone()).or_default();
        if child.status.closed() || child.session_id.as_ref().is_some_and(|prior| prior != &id) {
            return;
        }
        child.session_id = Some(id);
        child.status = if writable {
            ChildStatus::Live
        } else {
            ChildStatus::ReadOnly
        };
        self.persist_child_view(&key);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_child_activity(
        &mut self,
        parent: &str,
        turn: &str,
        session: &str,
        tool: String,
        target: Option<String>,
        output_preview: Option<String>,
        failed: bool,
    ) {
        if let Some(key) =
            self.children
                .activity(parent, turn, session, tool, target, output_preview, failed)
        {
            self.persist_child_view(&key);
        }
    }

    pub(super) fn record_child_transcript(
        &mut self,
        parent: &str,
        turn: &str,
        session: &str,
        kind: ChildTranscriptKind,
        text: String,
    ) {
        if let Some(key) = self.children.transcript(parent, turn, session, kind, text) {
            self.persist_child_view(&key);
        }
    }

    pub(crate) fn refresh_child_transcript(&mut self, key: &ChildKey) -> bool {
        let Some(entry) = key.entry(self).cloned() else {
            return false;
        };
        if self
            .children
            .get(key)
            .is_some_and(|c| c.session_id.is_some() || !c.events.is_empty())
        {
            return false;
        }
        let turn_work_log: Vec<WorkLogEntry> = self
            .timelines
            .get(&key.parent)
            .and_then(|items| {
                items.iter().find_map(|item| match item {
                    TimelineItem::AssistantTurn { id, work_log, .. } if id == &key.turn => {
                        Some(work_log.clone())
                    }
                    _ => None,
                })
            })
            .unwrap_or_default();
        let parent_session_dir = self.thread_session_dir(&key.parent);
        let loaded = load_external_child_transcript_in_dir(
            &key.parent,
            Some(&parent_session_dir),
            &entry,
            &turn_work_log,
        );
        let child = self.children.threads.entry(key.clone()).or_default();
        if child.external == loaded {
            return false;
        }
        child.external = loaded;
        true
    }

    pub(super) fn maybe_refresh_active_external_child(&mut self, thread_id: &str, turn_id: &str, entry_id: &str) {
        let Some(key) = self.active_child().cloned() else {
            return;
        };
        if key.parent != thread_id || key.turn != turn_id {
            return;
        }
        let matches_call = key.call == entry_id;
        let matches_agent = self
            .children
            .get(&key)
            .and_then(|c| c.external.as_ref())
            .and_then(|e| e.agent_id.as_deref())
            .is_some_and(|aid| entry_belongs_to_agent(entry_id, aid));
        if matches_call || matches_agent {
            let _ = self.refresh_child_transcript(&key);
        }
    }

    pub(crate) fn toggle_child_thinking_collapsed(&mut self, key: &ChildKey, idx: usize) {
        if let Some(child) = self.children.threads.get_mut(key)
            && !child.collapsed_thinking.remove(&idx)
        {
            child.collapsed_thinking.insert(idx);
        }
    }

    pub(crate) fn toggle_child_tool_expanded(&mut self, key: &ChildKey, idx: usize) {
        if let Some(child) = self.children.threads.get_mut(key)
            && !child.expanded_tools.remove(&idx)
        {
            child.expanded_tools.insert(idx);
        }
    }

    pub(crate) fn open_child(&mut self, turn: &str, call: &str) -> bool {
        let Some(parent) = &self.active_thread_id else {
            return false;
        };
        let key = ChildKey::new(parent, turn, call);
        if key.entry(self).is_none() {
            return false;
        }
        self.summary_expand.narrow_overlay_expanded = false;
        if !self.children.threads.contains_key(&key) {
            let saved = self
                .db
                .load_child_conversation_view(parent, turn, call)
                .inspect_err(|err| tracing::warn!(%err, "could not load child conversation view"))
                .ok()
                .flatten()
                .and_then(|raw| ChildThread::from_projection(&raw));
            self.children
                .threads
                .insert(key.clone(), saved.unwrap_or_default());
        }
        let _ = self.refresh_child_transcript(&key);
        self.remember_dock_item(super::right_tabs::DockItem::Child(key.clone()));
        self.selected_room_inspector = None;
        self.children.selected = Some(key);
        self.right_dock_open = true;
        self.right_dock_tab = RightDockTab::ChildConversation;
        self.child_review_expanded = false;
        self.diff_review_expanded = false;
        self.blackboard_expanded = false;
        self.fact_cloud_expanded = false;
        self.research_expanded = false;
        true
    }

    pub(crate) fn selected_child(&self) -> Option<&ChildKey> {
        self.children.selected.as_ref().filter(|key| {
            self.primary_mode == PrimaryMode::Workspace
                && self.active_thread_id.as_ref() == Some(&key.parent)
                && key.entry(self).is_some()
        })
    }

    pub(crate) fn active_child(&self) -> Option<&ChildKey> {
        (self.right_dock_open && self.right_dock_tab == RightDockTab::ChildConversation)
            .then(|| self.selected_child())
            .flatten()
    }

    pub(crate) fn edit_child(&mut self, key: &ChildKey, text: String) {
        if self.active_child() == Some(key)
            && let Some(child) = self.children.threads.get_mut(key)
            && child.accepts_input()
        {
            child.draft = text;
            child.rejected = false;
        }
    }

    pub(crate) fn submit_child(&mut self, key: &ChildKey) {
        if self.active_child() != Some(key)
            || self.workspace_storage_error.is_some()
            || !key
                .entry(self)
                .is_some_and(|e| e.status == ToolStatus::Running)
        {
            return;
        }
        let Some(child) = self.children.threads.get_mut(key) else {
            return;
        };
        if !child.accepts_input() || child.draft.trim().is_empty() {
            return;
        }
        let Some(session) = child.session_id.clone() else {
            return;
        };
        if child.draft.len() > 16384 {
            child.rejected = true;
            return;
        }
        let request = Uuid::new_v4().to_string();
        if self.local_sessions.get(&key.parent).is_some_and(|h| {
            h.turn_id == key.turn
                && h.send_child(session, request.clone(), child.draft.trim().to_owned())
        }) {
            child.pending = Some(request);
        } else {
            child.status = ChildStatus::Disconnected;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_receipts_require_the_owner_turn_session_and_pending_request() {
        let mut state = ChildThreads::default();
        let key = ChildKey::new("owner", "turn", "call");
        state.threads.insert(
            key.clone(),
            ChildThread {
                session_id: Some("session".into()),
                status: ChildStatus::Live,
                draft: "Review the index".into(),
                pending: Some("request".into()),
                ..Default::default()
            },
        );
        for (parent, turn, session, request) in [
            ("other", "turn", "session", "request"),
            ("owner", "stale", "session", "request"),
            ("owner", "turn", "call", "request"),
            ("owner", "turn", "session", "old"),
        ] {
            state.receipt(parent, turn, session, request, ChildDelivery::Queued);
        }
        state.receipt(
            "owner",
            "turn",
            "session",
            "request",
            ChildDelivery::Received,
        );
        assert!(state.threads[&key].events.is_empty());
        assert_eq!(state.threads[&key].draft, "Review the index");
        state.receipt("owner", "turn", "session", "request", ChildDelivery::Queued);
        state.disconnect("owner", "turn");
        state.receipt(
            "owner",
            "turn",
            "session",
            "request",
            ChildDelivery::Received,
        );
        let child = &state.threads[&key];
        assert_eq!(child.status, ChildStatus::Disconnected);
        assert!(!child.accepts_input());
        assert!(matches!(
            child.events.as_slice(),
            [ChildEvent::Message {
                received: false,
                ..
            }]
        ));
    }

    #[test]
    fn stored_child_projection_restores_receipts_but_never_sending_or_drafts() {
        let original = ChildThread {
            session_id: Some("docs-1".into()),
            status: ChildStatus::Live,
            draft: "private unsent draft".into(),
            pending: Some("private pending command".into()),
            events: vec![
                ChildEvent::Message {
                    text: "Reviewed index".into(),
                    received: true,
                },
                ChildEvent::Message {
                    text: "Wait for follow-up".into(),
                    received: false,
                },
            ],
            ..Default::default()
        };
        let saved = original.projection().unwrap();
        assert!(!saved.contains("private"));
        let recovered = ChildThread::from_projection(&saved).unwrap();
        assert_eq!(recovered.status, ChildStatus::Disconnected);
        assert!(recovered.pending.is_none());
        assert!(!recovered.accepts_input());
        assert!(recovered.draft.is_empty());
        assert!(matches!(recovered.events.as_slice(), [
            ChildEvent::Message { text, received: true },
            ChildEvent::Message { received: false, .. },
        ] if text == "Reviewed index"));
    }

    #[test]
    fn child_log_is_not_a_write_capability() {
        let mut state = ChildThreads::default();
        let key = ChildKey::new("parent", "turn", "call");
        state.progress("parent", "turn", "call", 1);
        assert!(!state.settle(&key, false));
        state.disconnect("parent", "turn");
        let log = &state.threads[&key];
        assert!(log.session_id.is_none());
        assert_eq!(log.status, ChildStatus::Log);
        assert!(!log.accepts_input());
        assert!(
            crate::state::live_turn::parse_stream_json_line(
                r#"{"type":"tool_call_delta","name":"spawn_subagent","call_id":"fragment"}"#,
                "parent",
                "turn",
            )
            .is_none()
        );
    }
}
