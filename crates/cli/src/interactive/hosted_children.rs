//! Ephemeral capabilities belonging to one desktop-stdio owner. Only a native
//! child executing inside the spawn task can register its actual SessionState.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use anyhow::Result;
use qioqio_core::{EventLog, EventPayload, SessionState, SessionStatus, SteeringMessage, TaskId};
use qioqio_daemon::local_session::{ChildDelivery, ChildTranscriptKind, LocalSessionOutput};

use crate::policy::RuntimePolicyPlugin;
use crate::wiring::stream_json::write_line;

const MAX_TRANSCRIPT_PROMPT_CHARS: usize = 8_192;
const MAX_TRANSCRIPT_TEXT_CHARS: usize = 16_384;
const MAX_TOOL_TARGET_CHARS: usize = 160;
const MAX_TOOL_OUTPUT_PREVIEW_CHARS: usize = 600;

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn summarize_tool_call_target(args: &serde_json::Value) -> Option<String> {
    let obj = args.as_object()?;
    for key in [
        "file_path",
        "path",
        "command",
        "pattern",
        "query",
        "url",
        "glob",
        "task",
        "key",
        "description",
    ] {
        if let Some(val) = obj.get(key).and_then(serde_json::Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
                return Some(truncate_chars(first_line, MAX_TOOL_TARGET_CHARS));
            }
        }
    }
    None
}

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
    tool_targets: HashMap<String, String>,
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
        if call.is_empty() || policy.upgrade().is_none() {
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
                tool_targets: HashMap::new(),
            });
        }
    }

    pub(super) async fn report_all(&self, redactor: &crate::policy::SecretRedactor) -> Result<()> {
        let calls: Vec<String> = self
            .0
            .lock()
            .ok()
            .map(|children| children.keys().cloned().collect())
            .unwrap_or_default();
        for call in calls {
            self.report(&call, false, redactor).await?;
        }
        Ok(())
    }

    pub(super) async fn report(
        &self,
        call: &str,
        settled: bool,
        redactor: &crate::policy::SecretRedactor,
    ) -> Result<()> {
        let (session_id, log, cursor, pending, mut tool_targets) = {
            let Ok(mut children) = self.0.lock() else {
                return Ok(());
            };
            let Some(child) = children.get_mut(call) else {
                return Ok(());
            };
            if !settled && !child.advertised {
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
                child.tool_targets.clone(),
            );
            if settled {
                children.remove(call);
            }
            snapshot
        };
        // Forward redacted conversation turns, thinking blocks, and tool activity once per event.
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
                EventPayload::UserInput { content, .. } => {
                    let clean = truncate_chars(
                        &redactor.redact_str(&content),
                        MAX_TRANSCRIPT_PROMPT_CHARS,
                    );
                    if !clean.is_empty() {
                        write_line(&LocalSessionOutput::LocalChildTranscript {
                            session_id: session_id.clone(),
                            kind: ChildTranscriptKind::Prompt,
                            text: clean,
                        })?;
                    }
                }
                EventPayload::ModelResponse {
                    content,
                    reasoning_content,
                    ..
                } => {
                    if let Some(rc) = reasoning_content {
                        let clean = truncate_chars(
                            &redactor.redact_str(&rc),
                            MAX_TRANSCRIPT_TEXT_CHARS,
                        );
                        if !clean.is_empty() {
                            write_line(&LocalSessionOutput::LocalChildTranscript {
                                session_id: session_id.clone(),
                                kind: ChildTranscriptKind::Thinking,
                                text: clean,
                            })?;
                        }
                    }
                    let clean = truncate_chars(
                        &redactor.redact_str(&content),
                        MAX_TRANSCRIPT_TEXT_CHARS,
                    );
                    if !clean.is_empty() {
                        write_line(&LocalSessionOutput::LocalChildTranscript {
                            session_id: session_id.clone(),
                            kind: ChildTranscriptKind::Assistant,
                            text: clean,
                        })?;
                    }
                }
                EventPayload::ToolCall {
                    call_id, arguments, ..
                } => {
                    if let Some(target) = summarize_tool_call_target(&arguments) {
                        tool_targets.insert(call_id.to_string(), redactor.redact_str(&target));
                    }
                }
                EventPayload::ToolResult {
                    call_id,
                    tool_name,
                    output,
                    ..
                } => {
                    let target = tool_targets.remove(call_id.as_str());
                    let preview = truncate_chars(
                        &redactor.redact_str(&output.content),
                        MAX_TOOL_OUTPUT_PREVIEW_CHARS,
                    );
                    write_line(&LocalSessionOutput::LocalChildActivity {
                        session_id: session_id.clone(),
                        tool: redactor.redact_str(&tool_name),
                        failed: output.is_error,
                        target,
                        output_preview: (!preview.is_empty()).then_some(preview),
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
            child.tool_targets = tool_targets;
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
