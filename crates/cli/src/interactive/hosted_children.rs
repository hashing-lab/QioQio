//! Ephemeral capabilities belonging to one desktop-stdio owner. Only a native
//! child executing inside the spawn task can register its actual SessionState.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use anyhow::Result;
use qioqio_core::{EventLog, EventPayload, SessionState, SessionStatus, SteeringMessage, TaskId};
use qioqio_daemon::local_session::{ChildDelivery, LocalSessionOutput};

use crate::policy::RuntimePolicyPlugin;
use crate::wiring::stream_json::write_line;

#[derive(Default)]
pub(crate) struct ChildSessions(Mutex<HashMap<String, Child>>);

struct Child {
    id: String,
    session: Weak<dyn SessionState>,
    policy: Weak<RuntimePolicyPlugin>,
    advertised: bool,
    // This log lives only until settlement. It does not keep the actor alive.
    log: Arc<dyn EventLog>,
    cursor: Option<qioqio_core::EventId>,
    pending: Option<(String, String)>,
}

fn ordinary_scenario(id: &str) -> bool {
    matches!(
        id,
        "infinity"
            | "software-dev"
            | "general-collab-proposal"
            | "research-fast"
            | "deep-research"
    )
}

impl Child {
    fn writable(&self) -> bool {
        let Some(policy) = self.policy.upgrade() else {
            return false;
        };
        let profile = policy.profile_snapshot();
        ordinary_scenario(&profile.scenario.id)
            && policy.hosted_tools().is_some_and(|tools| {
                let mask = tools.scenario_mask(&profile);
                ["spawn_subagent", "steer_subagent"]
                    .iter()
                    .all(|name| mask.iter().any(|s| s == name))
            })
    }
}

impl ChildSessions {
    pub(crate) fn observe(
        &self,
        call: &str,
        session: &Arc<dyn SessionState>,
        policy: &Weak<RuntimePolicyPlugin>,
    ) {
        if call.is_empty()
            || !policy
                .upgrade()
                .is_some_and(|p| ordinary_scenario(&p.profile_snapshot().scenario.id))
        {
            return;
        }
        if let Ok(mut children) = self.0.lock() {
            children.entry(call.to_owned()).or_insert_with(|| Child {
                id: session.session_id().to_string(),
                session: Arc::downgrade(session),
                policy: policy.clone(),
                advertised: false,
                log: session.event_log(),
                cursor: None,
                pending: None,
            });
        }
    }

    pub(super) async fn report(
        &self,
        call: &str,
        settled: bool,
        redactor: &crate::policy::SecretRedactor,
    ) -> Result<()> {
        let (session_id, log, cursor, pending) = {
            let Ok(mut children) = self.0.lock() else {
                return Ok(());
            };
            let Some(child) = children.get_mut(call) else {
                return Ok(());
            };
            if !settled {
                write_line(&LocalSessionOutput::LocalChild {
                    call_id: call.to_owned(),
                    session_id: child.id.clone(),
                    writable: child.writable() && child.session.upgrade().is_some(),
                })?;
                child.advertised = true;
            }
            let snapshot = (
                child.id.clone(),
                child.log.clone(),
                child.cursor.clone(),
                child.pending.clone(),
            );
            if settled {
                children.remove(call);
            }
            snapshot
        };
        // Only forward tool names and results, never model internals, arguments
        // or tool output. Read each new part of the native lineage once.
        let Ok(head) = log.head().await else {
            return Ok(());
        };
        let mut next = head.clone();
        let mut delta = Vec::new();
        while next != cursor {
            let Some(id) = next else { break };
            let Ok(Some(event)) = log.get(&id).await else {
                return Ok(());
            };
            next = event.parent_id;
            delta.push(event.payload);
        }
        let mut consumed = false;
        for event in delta.into_iter().rev() {
            match event {
                EventPayload::ToolResult {
                    tool_name, output, ..
                } => {
                    write_line(&LocalSessionOutput::LocalChildActivity {
                        session_id: session_id.clone(),
                        tool: redactor.redact_str(&tool_name),
                        failed: output.is_error,
                    })?;
                }
                EventPayload::SteeringInject { source, .. } => {
                    if let Some((request, expected)) = &pending
                        && source == *expected
                    {
                        write_line(&LocalSessionOutput::LocalChildReceipt {
                            session_id: session_id.clone(),
                            request_id: request.clone(),
                            delivery: ChildDelivery::Received,
                        })?;
                        consumed = true;
                    }
                }
                _ => {}
            }
        }
        if let Ok(mut children) = self.0.lock()
            && let Some(child) = children.get_mut(call)
        {
            child.cursor = head;
            if consumed {
                child.pending = None;
            }
        }
        Ok(())
    }

    pub(super) async fn send(&self, id: &str, request: &str, text: &str) -> ChildDelivery {
        if request.is_empty() || request.len() > 128 || text.trim().is_empty() || text.len() > 16384
        {
            return ChildDelivery::Rejected;
        }
        let (session, source) = {
            let Ok(mut children) = self.0.lock() else {
                return ChildDelivery::Unavailable;
            };
            let Some(child) = children.values_mut().find(|c| c.id == id && c.advertised) else {
                return ChildDelivery::Unavailable;
            };
            if !child.writable() {
                return ChildDelivery::ReadOnly;
            }
            if child.pending.is_some() {
                return ChildDelivery::Rejected;
            }
            let Some(session) = child.session.upgrade() else {
                return ChildDelivery::Unavailable;
            };
            let source = format!("desktop-child/{}", TaskId::new());
            child.pending = Some((request.to_owned(), source.clone()));
            (session, source)
        };
        // Never resolve a role, steer the leader, or record this private message
        // in the leader's history. This is M11's native child queue.
        if session.status().await == SessionStatus::Active
            && session
                .push_steering(SteeringMessage::new(text.trim(), source.clone()))
                .await
                .is_ok()
        {
            ChildDelivery::Queued
        } else {
            // A failed enqueue is not a pending delivery. Clear only our own
            // slot so a subsequent request can use a still-live child.
            if let Ok(mut children) = self.0.lock()
                && let Some(child) = children.values_mut().find(|child| child.id == id)
                && child
                    .pending
                    .as_ref()
                    .is_some_and(|(req, origin)| req == request && origin == &source)
            {
                child.pending = None;
            }
            ChildDelivery::Unavailable
        }
    }
}
