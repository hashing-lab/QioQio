use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::blackboard::{BlackboardLayer, BlackboardOp};
use crate::error::{CoreError, CoreResult};
use crate::model::{ChatMessage, FinishReason, ToolCallSpec};
use crate::session_lock::{
    SessionOwnerInfo, SessionWriteLock, canonical_event_log_path, canonical_lock_path,
};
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_content: Option<String>,
        tool_calls: Vec<ToolCallSpec>,
        usage: TokenUsage,
        finish_reason: FinishReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        opaque_state: Option<Value>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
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
    read_only: bool,
    write_lock: Option<Arc<SessionWriteLock>>,
    state: RwLock<JsonlLogState>,
}

impl JsonlTreeEventLog {
    fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
        let mut os: OsString = base.as_os_str().to_os_string();
        os.push(suffix);
        PathBuf::from(os)
    }

    fn write_head_atomic(head_path: &Path, head: Option<&EventId>) -> CoreResult<()> {
        let tmp_suffix = format!(".tmp.{}", std::process::id());
        Self::write_head_with_suffix(head_path, head, &tmp_suffix)
    }

    fn write_head_with_suffix(
        head_path: &Path,
        head: Option<&EventId>,
        tmp_suffix: &str,
    ) -> CoreResult<()> {
        let tmp_path = Self::sidecar_path(head_path, tmp_suffix);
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
        if let Err(err) = std::fs::rename(&tmp_path, head_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(CoreError::Io(err));
        }
        #[cfg(unix)]
        if let Some(parent) = head_path.parent().filter(|p| !p.as_os_str().is_empty())
            && let Ok(dir) = File::open(parent)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }

    /// Validates that a headless (legacy pre-sidecar) log forms a single unambiguous linear chain.
    /// Rejects dangling parent references and branched trees (multiple roots or any fork) so an
    /// abnormally missing `.head` never silently selects an arbitrary branch.
    fn validate_headless_legacy_chain(state: &EventLogState, path: &Path, head_path: &Path) -> CoreResult<()> {
        let mut root_count = 0usize;
        let mut children_per_parent: HashMap<&EventId, usize> = HashMap::new();
        for ev in &state.events {
            match &ev.parent_id {
                None => {
                    root_count += 1;
                    if root_count > 1 {
                        return Err(CoreError::EventLog(format!(
                            "head sidecar '{}' missing for multi-root event log '{}'; refusing ambiguous tail recovery",
                            head_path.display(),
                            path.display()
                        )));
                    }
                }
                Some(pid) => {
                    let count = children_per_parent.entry(pid).or_insert(0);
                    *count += 1;
                    if *count > 1 {
                        return Err(CoreError::EventLog(format!(
                            "head sidecar '{}' missing for branched event log '{}' (parent '{}' has multiple children); refusing ambiguous tail recovery",
                            head_path.display(),
                            path.display(),
                            pid
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    fn read_disk_head(head_path: &Path) -> CoreResult<Option<Option<EventId>>> {
        if !head_path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read(head_path)?;
        let sidecar: HeadSidecar = serde_json::from_slice(&raw).map_err(|err| {
            CoreError::EventLog(format!(
                "corrupt head sidecar '{}': {err}",
                head_path.display()
            ))
        })?;
        Ok(Some(sidecar.head))
    }

    /// Opens an event log strictly for read-only inspection (never acquires a write lock and
    /// never truncates/modifies disk state; `append` and `set_head` fail closed).
    pub fn open_read_only(path: impl AsRef<Path>) -> CoreResult<Self> {
        Self::open_inner(path.as_ref(), true, None)
    }

    /// Opens an event log using an already-acquired [`SessionWriteLock`] (verified against the
    /// canonical lock path of `path`).
    pub fn open_with_lock(path: impl AsRef<Path>, lock: Arc<SessionWriteLock>) -> CoreResult<Self> {
        if !lock.is_held() {
            return Err(CoreError::InvalidState(format!(
                "cannot open event log '{}' with a released session lock",
                path.as_ref().display()
            )));
        }
        let expected = canonical_lock_path(path.as_ref())?;
        if lock.lock_path() != expected {
            return Err(CoreError::InvalidState(format!(
                "session lock mismatch: held '{}' != expected '{}'",
                lock.lock_path().display(),
                expected.display()
            )));
        }
        Self::open_inner(path.as_ref(), false, Some(lock))
    }

    /// Acquires exclusive cross-process write ownership BEFORE reading the log or head, then opens
    /// the event log holding that lock for its full lifetime.
    pub fn open_exclusive(path: impl AsRef<Path>, owner: SessionOwnerInfo) -> CoreResult<Self> {
        let lock = Arc::new(SessionWriteLock::try_acquire(path.as_ref(), owner)?);
        Self::open_with_lock(path, lock)
    }

    /// Opens an event log for compatibility with local unit tests; any mutating `append` or
    /// `set_head` still enforces cross-process locking via [`SessionWriteLock`].
    pub fn open(path: impl AsRef<Path>) -> CoreResult<Self> {
        Self::open_inner(path.as_ref(), false, None)
    }

    fn open_inner(
        raw_path: &Path,
        read_only: bool,
        write_lock: Option<Arc<SessionWriteLock>>,
    ) -> CoreResult<Self> {
        let path = canonical_event_log_path(raw_path, !read_only)?;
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
                if !read_only {
                    let file = OpenOptions::new().write(true).open(&path)?;
                    file.set_len(u64::try_from(len).unwrap_or(u64::MAX))?;
                    file.sync_all()?;
                }
                len.min(bytes.len())
            } else {
                bytes.len()
            };
            let remaining = &bytes[..effective_len];
            ends_with_newline = remaining.is_empty() || remaining.ends_with(b"\n");
        }

        let recovered_head = if head_path.exists() {
            match Self::read_disk_head(&head_path)? {
                Some(Some(eid)) if state.index.contains_key(&eid) => Some(eid),
                Some(Some(missing)) => {
                    return Err(CoreError::EventLog(format!(
                        "head sidecar '{}' points to missing event '{}'; refusing to adopt uncommitted tail",
                        head_path.display(),
                        missing
                    )));
                }
                Some(None) => None,
                None => None,
            }
        } else if state.events.is_empty() {
            // Brand-new or empty log: materialize an explicit empty `.head` (`{"head": null}`)
            // BEFORE any first event can be appended so a crash/SIGKILL after the first JSONL
            // fsync and before the first head commit never promotes the uncommitted event.
            if !read_only {
                let init_suffix = format!(".init.{}", std::process::id());
                Self::write_head_with_suffix(&head_path, None, &init_suffix)?;
            }
            None
        } else {
            // Existing non-empty log without `.head` (legacy pre-sidecar format): accept only an
            // unambiguous single linear chain; fail closed on branched or dangling logs.
            Self::validate_headless_legacy_chain(&state, &path, &head_path)?;
            state.events.last().map(|e| e.id.clone())
        };

        state.head = recovered_head;

        Ok(Self {
            path,
            head_path,
            read_only,
            write_lock,
            state: RwLock::new(JsonlLogState {
                log: state,
                ends_with_newline,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn write_lock(&self) -> Option<&Arc<SessionWriteLock>> {
        self.write_lock.as_ref()
    }
}

#[async_trait]
impl EventLog for JsonlTreeEventLog {
    async fn append(&self, event: EventEnvelope) -> CoreResult<EventId> {
        if self.read_only {
            return Err(CoreError::InvalidState(format!(
                "cannot append to read-only event log '{}'",
                self.path.display()
            )));
        }
        let _transient_lock = match self.write_lock.as_ref() {
            Some(lock) => {
                if !lock.is_held() {
                    return Err(CoreError::InvalidState(format!(
                        "session write lock for '{}' has been released; refusing append",
                        self.path.display()
                    )));
                }
                None
            }
            None => Some(SessionWriteLock::try_acquire(
                &self.path,
                SessionOwnerInfo::current("event-log-append", None),
            )?),
        };

        let mut guard = self.state.write().await;
        if let Some(disk_head) = Self::read_disk_head(&self.head_path)?
            && disk_head != guard.log.head
        {
            return Err(CoreError::Conflict(format!(
                "event log head drifted on disk (in-memory={:?}, on-disk={:?}); refusing stale append",
                guard.log.head, disk_head
            )));
        }
        guard.log.validate_append(&event)?;

        // Ensure `.head` already records the prior committed head (`null` for new sessions, or the
        // recovered legacy tip for pre-sidecar logs) BEFORE writing the new event to `events.jsonl`.
        if !self.head_path.exists() {
            let init_suffix = format!(".init.{}", std::process::id());
            Self::write_head_with_suffix(&self.head_path, guard.log.head.as_ref(), &init_suffix)?;
        }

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
        let id = event.id.clone();
        let idx = guard.log.events.len();
        guard.log.index.insert(id.clone(), idx);
        guard.log.events.push(event);

        // Deterministic fault-injection hook for crash-before-head-commit tests (debug builds only).
        #[cfg(debug_assertions)]
        if std::env::var_os("QIOQIO_TEST_FAIL_BEFORE_HEAD_COMMIT").is_some() {
            return Err(CoreError::EventLog(
                "injected failure after event append and before head commit".to_owned(),
            ));
        }

        // Only advance in-memory `head` AFTER the atomic `.head` sidecar rename succeeds.
        Self::write_head_atomic(&self.head_path, Some(&id))?;
        guard.log.head = Some(id.clone());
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
        if self.read_only {
            return Err(CoreError::InvalidState(format!(
                "cannot set_head on read-only event log '{}'",
                self.path.display()
            )));
        }
        let _transient_lock = match self.write_lock.as_ref() {
            Some(lock) => {
                if !lock.is_held() {
                    return Err(CoreError::InvalidState(format!(
                        "session write lock for '{}' has been released; refusing set_head",
                        self.path.display()
                    )));
                }
                None
            }
            None => Some(SessionWriteLock::try_acquire(
                &self.path,
                SessionOwnerInfo::current("event-log-set-head", None),
            )?),
        };
        let mut guard = self.state.write().await;
        if let Some(disk_head) = Self::read_disk_head(&self.head_path)?
            && disk_head != guard.log.head
        {
            return Err(CoreError::Conflict(format!(
                "event log head drifted on disk (in-memory={:?}, on-disk={:?}); refusing stale head update",
                guard.log.head, disk_head
            )));
        }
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
