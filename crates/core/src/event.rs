use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::blackboard::{BlackboardLayer, BlackboardOp};
use crate::error::{CoreError, CoreResult};
use crate::model::{ChatMessage, FinishReason, ToolCallSpec};
use crate::tool::ToolOutput;
use crate::types::{
    AgentId, EventId, ExecutorKind, HookStage, ReasoningEffort, TokenUsage, ToolCallId,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: EventId,
    pub parent_id: Option<EventId>,
    pub timestamp: DateTime<Utc>,
    pub agent_id: AgentId,
    pub executor_kind: ExecutorKind,
    pub payload: EventPayload,
}

impl EventEnvelope {
    pub fn new(
        parent_id: Option<EventId>,
        agent_id: AgentId,
        executor_kind: ExecutorKind,
        payload: EventPayload,
    ) -> Self {
        Self {
            id: EventId::new(),
            parent_id,
            timestamp: Utc::now(),
            agent_id,
            executor_kind,
            payload,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventPayload {
    UserInput {
        content: String,
        #[serde(default)]
        metadata: BTreeMap<String, Value>,
    },
    SteeringInject {
        content: String,
        source: String,
    },
    ModelRequest {
        model: String,
        static_prefix_hash: String,
        message_count: usize,
        visible_tools: Vec<String>,
        reasoning_effort: Option<ReasoningEffort>,
    },
    ModelResponse {
        model: String,
        content: String,
        tool_calls: Vec<ToolCallSpec>,
        usage: TokenUsage,
        finish_reason: FinishReason,
    },
    ToolCall {
        call_id: ToolCallId,
        tool_name: String,
        arguments: Value,
    },
    ToolResult {
        call_id: ToolCallId,
        tool_name: String,
        output: ToolOutput,
        duration_ms: u64,
    },
    HookDecision {
        stage: HookStage,
        plugin_id: String,
        decision: String,
        reason: Option<String>,
    },
    ExternalAgentOutput {
        executor_id: String,
        stream: String,
        content: String,
        is_final: bool,
    },
    BlackboardMutation {
        op: BlackboardOp,
        key: String,
        layer: BlackboardLayer,
        author: AgentId,
    },
    CompactionCheckpoint {
        summary: String,
        pruned_up_to: EventId,
        pinned_constraints_hash: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        kept_messages: Vec<ChatMessage>,
    },
    VerificationResult {
        verifier: String,
        passed: bool,
        summary: String,
        diagnostics: Vec<String>,
    },
}

#[async_trait]
pub trait EventLog: Send + Sync {
    async fn append(&self, event: EventEnvelope) -> CoreResult<EventId>;
    async fn get(&self, id: &EventId) -> CoreResult<Option<EventEnvelope>>;
    async fn head(&self) -> CoreResult<Option<EventId>>;
    async fn set_head(&self, id: Option<EventId>) -> CoreResult<()>;
    async fn lineage(&self, tip: &EventId) -> CoreResult<Vec<EventEnvelope>>;
    async fn all_events(&self) -> CoreResult<Vec<EventEnvelope>>;
    async fn children(&self, parent_id: Option<&EventId>) -> CoreResult<Vec<EventId>>;
}

#[derive(Default)]
struct EventLogState {
    events: Vec<EventEnvelope>,
    index: HashMap<EventId, usize>,
    head: Option<EventId>,
}

impl EventLogState {
    fn validate_append(&self, event: &EventEnvelope) -> CoreResult<()> {
        if self.index.contains_key(&event.id) {
            return Err(CoreError::Conflict(format!(
                "duplicate event id '{}'",
                event.id
            )));
        }
        if event.parent_id.as_ref() == Some(&event.id) {
            return Err(CoreError::InvalidState(format!(
                "event '{}' cannot be its own parent",
                event.id
            )));
        }
        if let Some(pid) = &event.parent_id
            && !self.index.contains_key(pid)
        {
            return Err(CoreError::NotFound(format!(
                "parent event '{}' not found",
                pid
            )));
        }
        Ok(())
    }

    fn push_committed(&mut self, event: EventEnvelope) -> EventId {
        let id = event.id.clone();
        let idx = self.events.len();
        self.events.push(event);
        self.index.insert(id.clone(), idx);
        self.head = Some(id.clone());
        id
    }

    fn validate_head(&self, id: Option<&EventId>) -> CoreResult<()> {
        if let Some(eid) = id
            && !self.index.contains_key(eid)
        {
            return Err(CoreError::NotFound(format!("head event '{}' not found", eid)));
        }
        Ok(())
    }

    fn lineage(&self, tip: &EventId) -> CoreResult<Vec<EventEnvelope>> {
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        let mut current = Some(tip.clone());
        let max_iters = self.events.len().saturating_add(1);

        for _ in 0..max_iters {
            let Some(cur_id) = current else {
                break;
            };
            if !visited.insert(cur_id.clone()) {
                return Err(CoreError::InvalidState(
                    "cycle detected in event lineage".to_owned(),
                ));
            }
            let idx = self.index.get(&cur_id).ok_or_else(|| {
                CoreError::NotFound(format!("ancestor event '{}' not found", cur_id))
            })?;
            let ev = &self.events[*idx];
            chain.push(ev.clone());
            current = ev.parent_id.clone();
        }

        if current.is_some() {
            return Err(CoreError::InvalidState(
                "cycle detected in event lineage".to_owned(),
            ));
        }

        chain.reverse();
        Ok(chain)
    }

    fn children(&self, parent_id: Option<&EventId>) -> Vec<EventId> {
        self.events
            .iter()
            .filter(|ev| ev.parent_id.as_ref() == parent_id)
            .map(|ev| ev.id.clone())
            .collect()
    }
}

#[derive(Default)]
pub struct InMemoryEventLog {
    state: RwLock<EventLogState>,
}

impl InMemoryEventLog {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl EventLog for InMemoryEventLog {
    async fn append(&self, event: EventEnvelope) -> CoreResult<EventId> {
        let mut guard = self.state.write().await;
        guard.validate_append(&event)?;
        Ok(guard.push_committed(event))
    }

    async fn get(&self, id: &EventId) -> CoreResult<Option<EventEnvelope>> {
        let guard = self.state.read().await;
        Ok(guard
            .index
            .get(id)
            .and_then(|&idx| guard.events.get(idx).cloned()))
    }

    async fn head(&self) -> CoreResult<Option<EventId>> {
        let guard = self.state.read().await;
        Ok(guard.head.clone())
    }

    async fn set_head(&self, id: Option<EventId>) -> CoreResult<()> {
        let mut guard = self.state.write().await;
        guard.validate_head(id.as_ref())?;
        guard.head = id;
        Ok(())
    }

    async fn lineage(&self, tip: &EventId) -> CoreResult<Vec<EventEnvelope>> {
        let guard = self.state.read().await;
        guard.lineage(tip)
    }

    async fn all_events(&self) -> CoreResult<Vec<EventEnvelope>> {
        let guard = self.state.read().await;
        Ok(guard.events.clone())
    }

    async fn children(&self, parent_id: Option<&EventId>) -> CoreResult<Vec<EventId>> {
        let guard = self.state.read().await;
        Ok(guard.children(parent_id))
    }
}

#[derive(Serialize, Deserialize)]
struct HeadSidecar {
    head: Option<EventId>,
}

struct JsonlLogState {
    log: EventLogState,
    ends_with_newline: bool,
}

pub struct JsonlTreeEventLog {
    path: PathBuf,
    head_path: PathBuf,
    state: RwLock<JsonlLogState>,
}

impl JsonlTreeEventLog {
    fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
        let mut os: OsString = base.as_os_str().to_os_string();
        os.push(suffix);
        PathBuf::from(os)
    }

    fn write_head_atomic(head_path: &Path, head: Option<&EventId>) -> CoreResult<()> {
        let tmp_path = Self::sidecar_path(head_path, ".tmp");
        let payload = serde_json::to_vec(&HeadSidecar {
            head: head.cloned(),
        })?;
        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp_path, head_path)?;
        Ok(())
    }

    pub fn open(path: impl AsRef<Path>) -> CoreResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let head_path = Self::sidecar_path(&path, ".head");

        let mut state = EventLogState::default();
        let mut ends_with_newline = true;

        if path.exists() {
            let bytes = std::fs::read(&path)?;
            let mut pos = 0usize;
            let mut last_valid_end = 0usize;
            let mut truncate_to: Option<usize> = None;

            while pos < bytes.len() {
                let rel_nl = bytes[pos..].iter().position(|&b| b == b'\n');
                let (line_end, has_nl, next_pos) = match rel_nl {
                    Some(offset) => (pos + offset, true, pos + offset + 1),
                    None => (bytes.len(), false, bytes.len()),
                };
                let is_last_line = next_pos == bytes.len();
                let line_slice = &bytes[pos..line_end];
                let line_str = match std::str::from_utf8(line_slice) {
                    Ok(s) => s,
                    Err(err) => {
                        if is_last_line && !has_nl {
                            tracing::warn!(
                                path = %path.display(),
                                error = %err,
                                "recovering truncated non-utf8 trailing line in event log"
                            );
                            truncate_to = Some(last_valid_end);
                            break;
                        }
                        return Err(CoreError::EventLog(format!(
                            "non-utf8 event log line in {}: {err}",
                            path.display()
                        )));
                    }
                };
                let trimmed = line_str.trim();
                if trimmed.is_empty() {
                    last_valid_end = next_pos;
                    pos = next_pos;
                    continue;
                }

                match serde_json::from_str::<EventEnvelope>(trimmed) {
                    Ok(ev) => {
                        if state.index.contains_key(&ev.id) {
                            return Err(CoreError::EventLog(format!(
                                "duplicate event id '{}' in {}",
                                ev.id,
                                path.display()
                            )));
                        }
                        let idx = state.events.len();
                        state.index.insert(ev.id.clone(), idx);
                        state.events.push(ev);
                        last_valid_end = next_pos;
                    }
                    Err(err) => {
                        if is_last_line && !has_nl {
                            tracing::warn!(
                                path = %path.display(),
                                error = %err,
                                "recovering truncated trailing line in event log"
                            );
                            truncate_to = Some(last_valid_end);
                            break;
                        }
                        return Err(CoreError::EventLog(format!(
                            "corrupt event log record in {}: {err}",
                            path.display()
                        )));
                    }
                }

                pos = next_pos;
            }

            let effective_len = if let Some(len) = truncate_to {
                let file = OpenOptions::new().write(true).open(&path)?;
                file.set_len(u64::try_from(len).unwrap_or(u64::MAX))?;
                file.sync_all()?;
                len.min(bytes.len())
            } else {
                bytes.len()
            };
            let remaining = &bytes[..effective_len];
            ends_with_newline = remaining.is_empty() || remaining.ends_with(b"\n");
        }

        let recovered_head = if head_path.exists() {
            match std::fs::read(&head_path)
                .ok()
                .and_then(|raw| serde_json::from_slice::<HeadSidecar>(&raw).ok())
            {
                Some(sidecar) => match sidecar.head {
                    Some(eid) if state.index.contains_key(&eid) => Some(eid),
                    Some(missing) => {
                        tracing::warn!(
                            path = %head_path.display(),
                            missing_head = %missing,
                            "head sidecar points to missing event; recovering to last event"
                        );
                        state.events.last().map(|e| e.id.clone())
                    }
                    None => None,
                },
                None => {
                    tracing::warn!(
                        path = %head_path.display(),
                        "corrupt head sidecar; recovering to last event"
                    );
                    state.events.last().map(|e| e.id.clone())
                }
            }
        } else {
            state.events.last().map(|e| e.id.clone())
        };

        state.head = recovered_head;

        Ok(Self {
            path,
            head_path,
            state: RwLock::new(JsonlLogState {
                log: state,
                ends_with_newline,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[async_trait]
impl EventLog for JsonlTreeEventLog {
    async fn append(&self, event: EventEnvelope) -> CoreResult<EventId> {
        let mut guard = self.state.write().await;
        guard.log.validate_append(&event)?;

        let mut line = String::new();
        if !guard.ends_with_newline {
            line.push('\n');
        }
        line.push_str(&serde_json::to_string(&event)?);
        line.push('\n');

        let mut file: File = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        file.sync_data()?;

        guard.ends_with_newline = true;
        let id = guard.log.push_committed(event);
        Self::write_head_atomic(&self.head_path, guard.log.head.as_ref())?;
        Ok(id)
    }

    async fn get(&self, id: &EventId) -> CoreResult<Option<EventEnvelope>> {
        let guard = self.state.read().await;
        Ok(guard
            .log
            .index
            .get(id)
            .and_then(|&idx| guard.log.events.get(idx).cloned()))
    }

    async fn head(&self) -> CoreResult<Option<EventId>> {
        let guard = self.state.read().await;
        Ok(guard.log.head.clone())
    }

    async fn set_head(&self, id: Option<EventId>) -> CoreResult<()> {
        let mut guard = self.state.write().await;
        guard.log.validate_head(id.as_ref())?;
        Self::write_head_atomic(&self.head_path, id.as_ref())?;
        guard.log.head = id;
        Ok(())
    }

    async fn lineage(&self, tip: &EventId) -> CoreResult<Vec<EventEnvelope>> {
        let guard = self.state.read().await;
        guard.log.lineage(tip)
    }

    async fn all_events(&self) -> CoreResult<Vec<EventEnvelope>> {
        let guard = self.state.read().await;
        Ok(guard.log.events.clone())
    }

    async fn children(&self, parent_id: Option<&EventId>) -> CoreResult<Vec<EventId>> {
        let guard = self.state.read().await;
        Ok(guard.log.children(parent_id))
    }
}

#[cfg(test)]
mod tests;
