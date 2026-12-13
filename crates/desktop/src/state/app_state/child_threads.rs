//! A view of a delegation, scoped to a parent turn. Session IDs are supplied
//! only by the live host. Never restore a write capability from a work log.
use super::*;
use qioqio_daemon::local_session::ChildDelivery;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct ChildKey {
    pub(crate) parent: String,
    pub(crate) turn: String,
    pub(crate) call: String,
}

impl ChildKey {
    fn new(parent: &str, turn: &str, call: &str) -> Self {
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
    entry.kind == ToolKind::SubAgent
        && entry.title == "spawn_subagent"
        && !entry.id.trim().is_empty()
}

#[derive(Default)]
pub(crate) struct ChildThreads {
    pub(crate) selected: Option<ChildKey>,
    threads: HashMap<ChildKey, ChildThread>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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
    pub(crate) draft: String,
    pub(crate) rejected: bool,
    pending: Option<String>,
}

pub(crate) enum ChildEvent {
    Step(u64),
    Tool { name: String, failed: bool },
    Message { text: String, received: bool },
}

impl ChildThread {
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

    pub(super) fn disconnect(&mut self, parent: &str, turn: &str) {
        for (key, child) in &mut self.threads {
            if key.parent == parent
                && key.turn == turn
                && child.session_id.is_some()
                && !child.status.closed()
            {
                child.status = ChildStatus::Disconnected;
            }
        }
    }

    pub(super) fn activity(
        &mut self,
        parent: &str,
        turn: &str,
        session: &str,
        name: String,
        failed: bool,
    ) {
        if let Some((_, child)) = self.threads.iter_mut().find(|(k, c)| {
            k.parent == parent && k.turn == turn && c.session_id.as_deref() == Some(session)
        }) && !child.status.closed()
        {
            child.events.push(ChildEvent::Tool { name, failed });
        }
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

    pub(super) fn settle(&mut self, parent: &str, turn: &str, call: &str, failed: bool) {
        if let Some(child) = self.threads.get_mut(&ChildKey::new(parent, turn, call))
            && child.session_id.is_some()
            && !child.status.closed()
        {
            child.status = if failed {
                ChildStatus::Failed
            } else {
                ChildStatus::Completed
            };
        }
    }

    pub(super) fn receipt(
        &mut self,
        parent: &str,
        turn: &str,
        session: &str,
        request: &str,
        delivery: ChildDelivery,
    ) {
        let Some((_, child)) = self.threads.iter_mut().find(|(k, c)| {
            k.parent == parent
                && k.turn == turn
                && c.session_id.as_deref() == Some(session)
                && c.pending.as_deref() == Some(request)
        }) else {
            return;
        };
        if child.status.closed() {
            return;
        }
        match delivery {
            ChildDelivery::Queued if !child.queued() => {
                child.events.push(ChildEvent::Message {
                    text: std::mem::take(&mut child.draft),
                    received: false,
                });
                return;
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
            _ => return,
        }
        child.pending = None;
    }
}

impl DesktopStore {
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
        let child = self.children.threads.entry(key).or_default();
        if child.status.closed() || child.session_id.as_ref().is_some_and(|prior| prior != &id) {
            return;
        }
        child.session_id = Some(id);
        child.status = if writable {
            ChildStatus::Live
        } else {
            ChildStatus::ReadOnly
        };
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
        self.children.threads.entry(key.clone()).or_default();
        self.children.selected = Some(key);
        true
    }

    pub(crate) fn active_child(&self) -> Option<&ChildKey> {
        self.children.selected.as_ref().filter(|key| {
            self.primary_mode == PrimaryMode::Workspace
                && self.active_thread_id.as_ref() == Some(&key.parent)
                && key.entry(self).is_some()
        })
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
    fn child_log_is_not_a_write_capability() {
        let mut state = ChildThreads::default();
        let key = ChildKey::new("parent", "turn", "call");
        state.progress("parent", "turn", "call", 1);
        state.settle("parent", "turn", "call", false);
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
