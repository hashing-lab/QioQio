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
mod tests {
    use super::*;
    use crate::blackboard::BlackboardEntryKind;
    use serde_json::json;
    use uuid::Uuid;

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn make_event(parent_id: Option<EventId>, msg: &str) -> EventEnvelope {
        EventEnvelope::new(
            parent_id,
            AgentId::from_string("agent-1"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: msg.to_owned(),
                metadata: BTreeMap::new(),
            },
        )
    }

    #[test]
    fn event_payload_all_11_variants_serde_roundtrip() {
        let _ = BlackboardEntryKind::Fact;
        let variants = vec![
            EventPayload::UserInput {
                content: "hello".to_owned(),
                metadata: BTreeMap::from([("k".to_owned(), json!(1))]),
            },
            EventPayload::SteeringInject {
                content: "stop".to_owned(),
                source: "user".to_owned(),
            },
            EventPayload::ModelRequest {
                model: "claude".to_owned(),
                static_prefix_hash: "abc".to_owned(),
                message_count: 3,
                visible_tools: vec!["read".to_owned()],
                reasoning_effort: Some(ReasoningEffort::High),
            },
            EventPayload::ModelResponse {
                model: "claude".to_owned(),
                content: "ok".to_owned(),
                tool_calls: vec![ToolCallSpec::new(
                    ToolCallId::from_string("c1"),
                    "read",
                    json!({"path": "a.rs"}),
                )],
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    cached_tokens: 2,
                    cache_creation_tokens: 1,
                    reasoning_tokens: 3,
                },
                finish_reason: FinishReason::ToolCalls,
            },
            EventPayload::ToolCall {
                call_id: ToolCallId::from_string("c1"),
                tool_name: "read".to_owned(),
                arguments: json!({"path": "a.rs"}),
            },
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("c1"),
                tool_name: "read".to_owned(),
                output: ToolOutput::ok("contents"),
                duration_ms: 12,
            },
            EventPayload::HookDecision {
                stage: HookStage::OnStop,
                plugin_id: "m07".to_owned(),
                decision: "retry".to_owned(),
                reason: Some("tests failed".to_owned()),
            },
            EventPayload::ExternalAgentOutput {
                executor_id: "pi-acp".to_owned(),
                stream: "stdout".to_owned(),
                content: "done".to_owned(),
                is_final: true,
            },
            EventPayload::BlackboardMutation {
                op: BlackboardOp::Write,
                key: "finding/1".to_owned(),
                layer: BlackboardLayer::Working,
                author: AgentId::from_string("agent-2"),
            },
            EventPayload::CompactionCheckpoint {
                summary: "summary".to_owned(),
                pruned_up_to: EventId::from_string("ev-1"),
                pinned_constraints_hash: "hash123".to_owned(),
                kept_messages: vec![ChatMessage::user("recent")],
            },
            EventPayload::VerificationResult {
                verifier: "cargo_test".to_owned(),
                passed: true,
                summary: "all pass".to_owned(),
                diagnostics: vec!["0 failed".to_owned()],
            },
        ];

        assert_eq!(variants.len(), 11);
        for payload in variants {
            let val = serde_json::to_value(&payload).unwrap();
            assert!(val.get("type").is_some());
            let decoded: EventPayload = serde_json::from_value(val).unwrap();
            assert_eq!(decoded, payload);
        }

        // Backward compatibility: legacy CompactionCheckpoint JSON without `kept_messages`
        let legacy_json = json!({
            "type": "compaction_checkpoint",
            "summary": "old summary",
            "pruned_up_to": "ev-legacy",
            "pinned_constraints_hash": "abc"
        });
        let legacy_decoded: EventPayload = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(
            legacy_decoded,
            EventPayload::CompactionCheckpoint {
                summary: "old summary".to_owned(),
                pruned_up_to: EventId::from_string("ev-legacy"),
                pinned_constraints_hash: "abc".to_owned(),
                kept_messages: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn in_memory_log_append_tree_fork_and_lineage() {
        let log = InMemoryEventLog::new();
        let e1 = make_event(None, "1");
        let e1_id = log.append(e1).await.unwrap();
        let e2 = make_event(Some(e1_id.clone()), "2");
        let e2_id = log.append(e2).await.unwrap();
        let e3 = make_event(Some(e2_id.clone()), "3");
        let e3_id = log.append(e3).await.unwrap();

        log.set_head(Some(e1_id.clone())).await.unwrap();
        let e4 = make_event(Some(e1_id.clone()), "4");
        let e4_id = log.append(e4).await.unwrap();

        assert_eq!(log.head().await.unwrap(), Some(e4_id.clone()));

        let lin4: Vec<EventId> = log
            .lineage(&e4_id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(lin4, vec![e1_id.clone(), e4_id.clone()]);

        let lin3: Vec<EventId> = log
            .lineage(&e3_id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(lin3, vec![e1_id.clone(), e2_id.clone(), e3_id]);

        assert_eq!(
            log.children(Some(&e1_id)).await.unwrap(),
            vec![e2_id, e4_id]
        );
    }

    #[tokio::test]
    async fn event_log_rejects_duplicate_id_and_missing_parent() {
        let log = InMemoryEventLog::new();
        let e1 = make_event(None, "1");
        let e1_id = log.append(e1.clone()).await.unwrap();

        assert!(matches!(
            log.append(e1).await,
            Err(CoreError::Conflict(_))
        ));
        assert!(matches!(
            log.append(make_event(Some(EventId::from_string("missing")), "x"))
                .await,
            Err(CoreError::NotFound(_))
        ));
        assert!(matches!(
            log.set_head(Some(EventId::from_string("missing"))).await,
            Err(CoreError::NotFound(_))
        ));

        let mut self_parent = make_event(None, "self");
        self_parent.parent_id = Some(self_parent.id.clone());
        assert!(matches!(
            log.append(self_parent).await,
            Err(CoreError::InvalidState(_))
        ));

        assert_eq!(log.head().await.unwrap(), Some(e1_id));
    }

    #[tokio::test]
    async fn jsonl_tree_log_immutability_and_crash_reload() {
        let dir = TempDirGuard::new("qioqio-jsonl");
        let path = dir.path.join("events.jsonl");

        let (e1_id, e2_id, e3_id) = {
            let log = JsonlTreeEventLog::open(&path).unwrap();
            let e1 = log.append(make_event(None, "1")).await.unwrap();
            let e2 = log.append(make_event(Some(e1.clone()), "2")).await.unwrap();
            let e3 = log.append(make_event(Some(e2.clone()), "3")).await.unwrap();
            log.set_head(Some(e1.clone())).await.unwrap();
            (e1, e2, e3)
        };

        let raw = std::fs::read_to_string(&path).unwrap();
        assert_eq!(raw.lines().count(), 3);

        let reopened = JsonlTreeEventLog::open(&path).unwrap();
        assert_eq!(reopened.head().await.unwrap(), Some(e1_id.clone()));
        assert_eq!(reopened.all_events().await.unwrap().len(), 3);
        let lin: Vec<EventId> = reopened
            .lineage(&e3_id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(lin, vec![e1_id, e2_id, e3_id]);
    }

    #[tokio::test]
    async fn jsonl_tree_log_recovers_truncated_trailing_line() {
        let dir = TempDirGuard::new("qioqio-trunc");
        let path = dir.path.join("events.jsonl");

        let e1_id = {
            let log = JsonlTreeEventLog::open(&path).unwrap();
            log.append(make_event(None, "1")).await.unwrap()
        };

        // Simulate crash mid-append without trailing newline
        {
            let mut file = OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(br#"{"id":"broken","truncated":"#).unwrap();
        }

        let reopened = JsonlTreeEventLog::open(&path).unwrap();
        assert_eq!(reopened.all_events().await.unwrap().len(), 1);
        assert_eq!(reopened.head().await.unwrap(), Some(e1_id));

        // Corrupt middle line (with newline) must fail closed
        let bad_middle = dir.path.join("bad_middle.jsonl");
        std::fs::write(&bad_middle, "{broken}\n").unwrap();
        assert!(matches!(
            JsonlTreeEventLog::open(&bad_middle),
            Err(CoreError::EventLog(_))
        ));
    }

    #[tokio::test]
    async fn lineage_detects_cycle_and_missing_ancestor() {
        let dir = TempDirGuard::new("qioqio-cycle");
        let path = dir.path.join("events.jsonl");

        let id1 = EventId::from_string("e1");
        let id2 = EventId::from_string("e2");
        let mut ev1 = make_event(Some(id2.clone()), "1");
        ev1.id = id1.clone();
        let mut ev2 = make_event(Some(id1.clone()), "2");
        ev2.id = id2.clone();

        let mut ev3 = make_event(Some(EventId::from_string("missing-anc")), "3");
        ev3.id = EventId::from_string("e3");

        let content = format!(
            "{}\n{}\n{}\n",
            serde_json::to_string(&ev1).unwrap(),
            serde_json::to_string(&ev2).unwrap(),
            serde_json::to_string(&ev3).unwrap(),
        );
        std::fs::write(&path, content).unwrap();

        let log = JsonlTreeEventLog::open(&path).unwrap();
        assert!(matches!(
            log.lineage(&id1).await,
            Err(CoreError::InvalidState(_))
        ));
        assert!(matches!(
            log.lineage(&ev3.id).await,
            Err(CoreError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn jsonl_tree_log_recovers_truncated_multibyte_utf8_trailing_line() {
        let dir = TempDirGuard::new("qioqio-trunc-utf8");
        let path = dir.path.join("events.jsonl");

        let e1_id = {
            let log = JsonlTreeEventLog::open(&path).unwrap();
            log.append(make_event(None, "1")).await.unwrap()
        };

        // Simulate crash mid-multi-byte UTF-8 sequence without trailing newline
        {
            let mut file = OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(b"{\"id\":\"p\",\"content\":\"\xE4\xB8").unwrap();
        }

        let reopened = JsonlTreeEventLog::open(&path).unwrap();
        assert_eq!(reopened.all_events().await.unwrap().len(), 1);
        assert_eq!(reopened.head().await.unwrap(), Some(e1_id));

        // Append after recovery must succeed cleanly
        let e2_id = reopened
            .append(make_event(reopened.head().await.unwrap(), "2"))
            .await
            .unwrap();
        let reopened_again = JsonlTreeEventLog::open(&path).unwrap();
        assert_eq!(reopened_again.all_events().await.unwrap().len(), 2);
        assert_eq!(reopened_again.head().await.unwrap(), Some(e2_id));

        // Sole truncated multi-byte UTF-8 line recovers to empty log
        let sole_path = dir.path.join("sole_utf8.jsonl");
        std::fs::write(&sole_path, b"{\"id\":\"p\",\"content\":\"\xE4\xB8").unwrap();
        let sole = JsonlTreeEventLog::open(&sole_path).unwrap();
        assert!(sole.all_events().await.unwrap().is_empty());
        assert_eq!(std::fs::metadata(&sole_path).unwrap().len(), 0);

        // Newline-terminated invalid UTF-8 line must still fail closed
        let terminated_bad = dir.path.join("terminated_utf8.jsonl");
        std::fs::write(&terminated_bad, b"{\"id\":\"p\",\"content\":\"\xE4\xB8\n").unwrap();
        assert!(matches!(
            JsonlTreeEventLog::open(&terminated_bad),
            Err(CoreError::EventLog(_))
        ));
    }

    #[tokio::test]
    async fn jsonl_tree_log_appends_cleanly_after_valid_last_line_without_trailing_newline() {
        let dir = TempDirGuard::new("qioqio-no-nl");
        let path = dir.path.join("events.jsonl");

        let ev1 = make_event(None, "first");
        let ev1_id = ev1.id.clone();
        let json1 = serde_json::to_string(&ev1).unwrap();
        std::fs::write(&path, json1.as_bytes()).unwrap();

        let log = JsonlTreeEventLog::open(&path).unwrap();
        assert_eq!(log.all_events().await.unwrap().len(), 1);
        assert_eq!(log.head().await.unwrap(), Some(ev1_id.clone()));

        let ev2_id = log.append(make_event(Some(ev1_id.clone()), "second")).await.unwrap();
        let ev3_id = log.append(make_event(Some(ev2_id.clone()), "third")).await.unwrap();
        drop(log);

        let reopened = JsonlTreeEventLog::open(&path).unwrap();
        assert_eq!(reopened.all_events().await.unwrap().len(), 3);
        assert_eq!(reopened.head().await.unwrap(), Some(ev3_id.clone()));
        let lin: Vec<EventId> = reopened
            .lineage(&ev3_id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(lin, vec![ev1_id, ev2_id, ev3_id]);
    }
}
