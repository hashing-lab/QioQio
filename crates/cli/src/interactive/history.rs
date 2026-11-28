use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, ChatMessage, CoreError, CoreResult, Durability,
    EventEnvelope, EventId, EventLog, EventPayload, HarnessPlugin, HookDecision, ModelHookContext,
    PluginContext, PluginMetadata, Role, SandboxHandle, SandboxKind, SandboxProvider, SessionId,
    SessionState, TokenUsage, ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    WorktreeMergeQueue,
};
use qioqio_plugins::m05_context_hygiene::TreeRollbackHelper;
use qioqio_plugins::m06_sandbox_isolation::{
    PLUGIN_ID as M06_PLUGIN_ID, SandboxIsolationConfig, SandboxIsolationPlugin,
};
use qioqio_profiles::BlackboardBackend;
use qioqio_sandbox::{BlockedNetEvent, ScopedNetProxy};
use tokio::sync::{RwLock, broadcast, mpsc};

use crate::wiring::SandboxProxySource;

pub(crate) type ProxyObserverTx = mpsc::UnboundedSender<(Arc<ScopedNetProxy>, broadcast::Receiver<BlockedNetEvent>)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunUiState {
    Idle,
    Running,
    AwaitingApproval,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptKind {
    User,
    Assistant { model: String, reasoning: Option<String> },
    Steering { source: String },
    ToolCall { call_id: String, tool_name: String, arguments: String },
    ToolResult { call_id: String, tool_name: String, is_error: bool, duration_ms: u64 },
    Verification { verifier: String, passed: bool },
    HookDecision { stage: String, plugin_id: String, decision: String },
    Blackboard { op: String, key: String },
    Compaction { summary: String },
    ExternalOutput { executor_id: String, stream: String },
    System,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptEntry {
    pub event_id: Option<EventId>,
    pub timestamp: String,
    pub agent_id: String,
    pub kind: TranscriptKind,
    pub content: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionMetrics {
    pub profile_id: String,
    pub role: String,
    pub model: String,
    pub step_count: usize,
    pub usage: TokenUsage,
    pub cache_hit_rate: f64,
    pub head_event_id: Option<String>,
}

/// Maps a persisted `EventEnvelope` into a UI `TranscriptEntry`, skipping internal `ModelRequest`.
pub fn event_to_transcript_entry(env: &EventEnvelope) -> Option<TranscriptEntry> {
    let ts = env.timestamp.to_rfc3339();
    let agent_id = env.agent_id.as_str().to_owned();
    let event_id = Some(env.id.clone());
    let (kind, content) = match &env.payload {
        EventPayload::UserInput { content, .. } => (TranscriptKind::User, content.clone()),
        EventPayload::SteeringInject { content, source } => (TranscriptKind::Steering { source: source.clone() }, content.clone()),
        EventPayload::ModelRequest { .. } => return None,
        EventPayload::ModelResponse { model, content, tool_calls, .. } => {
            if content.trim().is_empty() && !tool_calls.is_empty() {
                return None;
            }
            (TranscriptKind::Assistant { model: model.clone(), reasoning: None }, content.clone())
        }
        EventPayload::ToolCall { call_id, tool_name, arguments } => {
            let args = serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_owned());
            (TranscriptKind::ToolCall { call_id: call_id.as_str().to_owned(), tool_name: tool_name.clone(), arguments: args.clone() }, args)
        }
        EventPayload::ToolResult { call_id, tool_name, output, duration_ms } => (
            TranscriptKind::ToolResult { call_id: call_id.as_str().to_owned(), tool_name: tool_name.clone(), is_error: output.is_error, duration_ms: *duration_ms },
            output.content.clone(),
        ),
        EventPayload::HookDecision { stage, plugin_id, decision, reason } => (
            TranscriptKind::HookDecision { stage: format!("{stage:?}"), plugin_id: plugin_id.clone(), decision: decision.clone() },
            reason.clone().unwrap_or_default(),
        ),
        EventPayload::ExternalAgentOutput { executor_id, stream, content, .. } => (
            TranscriptKind::ExternalOutput { executor_id: executor_id.clone(), stream: stream.clone() },
            content.clone(),
        ),
        EventPayload::BlackboardMutation { op, key, layer, .. } => (
            TranscriptKind::Blackboard { op: format!("{op:?}"), key: key.clone() },
            format!("{op:?} {key} ({layer:?})"),
        ),
        EventPayload::CompactionCheckpoint { summary, .. } => (TranscriptKind::Compaction { summary: summary.clone() }, summary.clone()),
        EventPayload::VerificationResult { verifier, passed, summary, diagnostics } => {
            let body = if diagnostics.is_empty() { summary.clone() } else { format!("{summary}\n{}", diagnostics.join("\n")) };
            (TranscriptKind::Verification { verifier: verifier.clone(), passed: *passed }, body)
        }
    };
    Some(TranscriptEntry { event_id, timestamp: ts, agent_id, kind, content })
}

pub fn build_transcript_from_lineage(lineage: &[EventEnvelope]) -> Vec<TranscriptEntry> {
    lineage.iter().filter_map(event_to_transcript_entry).collect()
}

pub fn compute_lineage_metrics(lineage: &[EventEnvelope], profile_id: &str, role: &str, default_model: &str) -> SessionMetrics {
    let (mut usage, mut step_count, mut model) = (TokenUsage::default(), 0usize, default_model.to_owned());
    for ev in lineage {
        match &ev.payload {
            EventPayload::ModelRequest { model: m, .. } if !m.trim().is_empty() => model = m.clone(),
            EventPayload::ModelResponse { model: m, usage: u, .. } => {
                step_count = step_count.saturating_add(1);
                usage.accumulate(u);
                if !m.trim().is_empty() {
                    model = m.clone();
                }
            }
            _ => {}
        }
    }
    let cache_hit_rate = if usage.input_tokens == 0 { 0.0 } else { usage.cached_tokens as f64 / usage.input_tokens as f64 };
    SessionMetrics {
        profile_id: profile_id.to_owned(),
        role: role.to_owned(),
        model,
        step_count,
        usage,
        cache_hit_rate,
        head_event_id: lineage.last().map(|e| e.id.as_str().to_owned()),
    }
}

/// Injects committed prior-turn `active_history` into `ModelHookContext::messages` without
/// mutating `static_system_prefix` or duplicating the current turn's `UserInput`.
pub struct InteractiveHistoryPlugin {
    meta: PluginMetadata,
    active_history: Arc<RwLock<Vec<ChatMessage>>>,
    turn_prefix_len: StdMutex<Option<usize>>,
    memory_workdir: Option<PathBuf>,
    untrusted_repo: Arc<AtomicBool>,
}

impl InteractiveHistoryPlugin {
    pub fn new(initial_history: Vec<ChatMessage>) -> Self {
        Self {
            meta: PluginMetadata {
                id: "cli_interactive_history".to_owned(),
                name: "interactive_history".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "Prepends prior-turn history after dynamic system projections while preserving static_system_prefix invariance.".to_owned(),
            },
            active_history: Arc::new(RwLock::new(initial_history)),
            turn_prefix_len: StdMutex::new(None),
            memory_workdir: None,
            untrusted_repo: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_project_memory(
        mut self,
        workdir: PathBuf,
        untrusted_repo: Arc<AtomicBool>,
    ) -> Self {
        self.memory_workdir = Some(workdir);
        self.untrusted_repo = untrusted_repo;
        self
    }

    pub fn history_handle(&self) -> Arc<RwLock<Vec<ChatMessage>>> {
        Arc::clone(&self.active_history)
    }
}

#[async_trait]
impl HarnessPlugin for InteractiveHistoryPlugin {
    fn metadata(&self) -> &PluginMetadata { &self.meta }

    async fn before_agent(&self, _ctx: &PluginContext, _start: &mut AgentStartContext) -> CoreResult<HookDecision> {
        let len = self.active_history.read().await.len();
        if let Ok(mut guard) = self.turn_prefix_len.lock() {
            *guard = Some(len);
        }
        Ok(HookDecision::Continue)
    }

    async fn before_model(&self, _ctx: &PluginContext, model_ctx: &mut ModelHookContext<'_>) -> CoreResult<HookDecision> {
        let already_injected_by_m02 = model_ctx.messages.iter().any(|m| {
            m.role == Role::System && m.content.contains("[Rule: .qioqio/MEMORY.md]")
        });
        if !already_injected_by_m02
            && let Some(workdir) = &self.memory_workdir
            && let Some(mem) = crate::interactive::memory_history::load_project_memory_for_prompt(
                workdir,
                self.untrusted_repo.load(Ordering::Relaxed),
            )
        {
            let insert_at = model_ctx
                .messages
                .iter()
                .position(|m| m.role != Role::System)
                .unwrap_or(model_ctx.messages.len());
            model_ctx.messages.insert(
                insert_at,
                ChatMessage::system(format!("[Project Memory (.qioqio/MEMORY.md)]\n{mem}")),
            );
        }
        if model_ctx.messages.iter().any(|m| m.role == Role::System && m.content.starts_with("Compaction summary:\n")) {
            return Ok(HookDecision::Continue);
        }
        let history = self.active_history.read().await;
        if history.is_empty() {
            return Ok(HookDecision::Continue);
        }
        let prefix_len = self.turn_prefix_len.lock().ok().and_then(|g| *g).unwrap_or(history.len()).min(history.len());
        if prefix_len == 0 {
            return Ok(HookDecision::Continue);
        }
        let insert_at = model_ctx.messages.iter().position(|m| m.role != Role::System).unwrap_or(model_ctx.messages.len());
        model_ctx.messages.splice(insert_at..insert_at, history[..prefix_len].iter().cloned());
        Ok(HookDecision::Continue)
    }

    async fn after_agent(&self, _ctx: &PluginContext, _outcome: &mut AgentRunOutcome) -> CoreResult<()> {
        if let Ok(mut guard) = self.turn_prefix_len.lock() {
            *guard = None;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct CachedSandboxEntry {
    provider: Arc<dyn SandboxProvider>,
    handle: SandboxHandle,
    last_verified: bool,
}

/// Wraps `SandboxIsolationPlugin` so a single `SandboxHandle` is provisioned once on Turn 1,
/// reused across all turns in `chat`, and merged/torn down once on explicit `teardown_session`.
pub struct PersistentSandboxPlugin {
    meta: PluginMetadata,
    config: SandboxIsolationConfig,
    provider: Option<Arc<dyn SandboxProvider>>,
    merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    inner: SandboxIsolationPlugin,
    cached_handles: RwLock<BTreeMap<SessionId, CachedSandboxEntry>>,
    proxy_source: SandboxProxySource,
    proxy_tx: Option<ProxyObserverTx>,
}

impl PersistentSandboxPlugin {
    pub fn new(
        config: SandboxIsolationConfig,
        provider: Option<Arc<dyn SandboxProvider>>,
        merge_queue: Option<Arc<dyn WorktreeMergeQueue>>,
    ) -> Self {
        let inner_cfg = SandboxIsolationConfig {
            auto_merge_on_success: false,
            teardown_on_exit: false,
            teardown_on_drop: false,
            ..config.clone()
        };
        let inner = SandboxIsolationPlugin::new(inner_cfg, provider.clone(), merge_queue.clone());
        Self {
            meta: PluginMetadata {
                id: M06_PLUGIN_ID.to_owned(),
                name: "persistent_sandbox_isolation".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Reuses a single SandboxHandle across turns and tears down on session exit.".to_owned(),
            },
            config,
            provider,
            merge_queue,
            inner,
            cached_handles: RwLock::new(BTreeMap::new()),
            proxy_source: SandboxProxySource::None,
            proxy_tx: None,
        }
    }

    pub(crate) fn with_proxy_observer(mut self, proxy_source: SandboxProxySource, proxy_tx: ProxyObserverTx) -> Self {
        self.proxy_source = proxy_source;
        self.proxy_tx = Some(proxy_tx);
        self
    }

    pub async fn current_handle(&self, session_id: &SessionId) -> Option<SandboxHandle> {
        self.cached_handles.read().await.get(session_id).map(|e| e.handle.clone())
    }

    pub async fn teardown_session(&self, merge_if_verified: bool) -> CoreResult<()> {
        let entries: Vec<(SessionId, CachedSandboxEntry)> = {
            let mut guard = self.cached_handles.write().await;
            std::mem::take(&mut *guard).into_iter().collect()
        };
        let mut first_err: Option<CoreError> = None;
        for (sid, entry) in entries {
            if merge_if_verified
                && entry.handle.kind == SandboxKind::GitWorktree
                && self.config.auto_merge_on_success
                && entry.last_verified
                && let Some(mq) = &self.merge_queue
            {
                match mq.detect_conflicts(&entry.handle, &self.config.target_branch).await {
                    Ok(report) if report.has_conflicts => {
                        first_err.get_or_insert_with(|| CoreError::Sandbox(format!(
                            "worktree merge conflict on {}: {:?}",
                            self.config.target_branch, report.conflicting_files
                        )));
                    }
                    Ok(_) => match mq.enqueue_rebase_merge(&entry.handle, &self.config.target_branch).await {
                        Ok(merge) if !merge.merged => {
                            first_err.get_or_insert(CoreError::Sandbox(merge.message));
                        }
                        Err(err) => { first_err.get_or_insert(err); }
                        _ => {}
                    },
                    Err(err) => { first_err.get_or_insert(err); }
                }
            }
            match self.inner.cleanup_session(&sid).await {
                Ok(true) => {}
                Ok(false) => if let Err(err) = entry.provider.teardown(&entry.handle).await {
                    first_err.get_or_insert(err);
                },
                Err(err) => { first_err.get_or_insert(err); }
            }
        }
        if let Some(err) = first_err { return Err(err); }
        Ok(())
    }
}

impl Drop for PersistentSandboxPlugin {
    fn drop(&mut self) {
        if !self.config.teardown_on_drop { return; }
        let remaining = std::mem::take(self.cached_handles.get_mut());
        if remaining.is_empty() { return; }
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            for (sid, entry) in remaining {
                rt.spawn(async move {
                    if let Err(err) = entry.provider.teardown(&entry.handle).await {
                        tracing::warn!(session_id = %sid, error = %err, "sandbox drop teardown failed");
                    }
                });
            }
        }
    }
}

#[async_trait]
impl HarnessPlugin for PersistentSandboxPlugin {
    fn metadata(&self) -> &PluginMetadata { &self.meta }

    async fn before_agent(&self, ctx: &PluginContext, start: &mut AgentStartContext) -> CoreResult<HookDecision> {
        if let Some(handle) = self.current_handle(&ctx.session_id).await {
            if !self.config.env_allowlist.is_empty() {
                start.env.retain(|k, _| self.config.env_allowlist.iter().any(|a| a == k));
            }
            start.work_dir = handle.work_dir.clone();
            start.env.insert("QIOQIO_SANDBOX_ID".to_owned(), handle.id.clone());
            start.env.insert("QIOQIO_SANDBOX_KIND".to_owned(), format!("{:?}", handle.kind).to_lowercase());
            start.sandbox_handle = Some(handle);
            return Ok(HookDecision::Continue);
        }
        let decision = self.inner.before_agent(ctx, start).await?;
        if matches!(decision, HookDecision::Continue)
            && let Some(handle) = start.sandbox_handle.clone()
            && let Some(provider) = self.provider.as_ref().or(ctx.sandbox.as_ref()).cloned()
        {
            if let Some(tx) = &self.proxy_tx
                && let Some(proxy) = self.proxy_source.proxy_for_handle(&handle.id)
            {
                let _ = tx.send((Arc::clone(&proxy), proxy.subscribe_blocked()));
            }
            self.cached_handles.write().await.insert(
                ctx.session_id.clone(),
                CachedSandboxEntry { provider, handle, last_verified: false },
            );
        }
        Ok(decision)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        self.inner.wrap_tool_call(ctx, tool_ctx, call, next).await
    }

    async fn after_agent(&self, ctx: &PluginContext, outcome: &mut AgentRunOutcome) -> CoreResult<()> {
        if let Some(entry) = self.cached_handles.write().await.get_mut(&ctx.session_id) {
            entry.last_verified = outcome.verified;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumePaths {
    pub session_dir: PathBuf,
    pub log_path: PathBuf,
    pub bb_path: PathBuf,
}

pub fn resolve_resume_paths(resume: &Path, explicit_session_dir: Option<&Path>, bb_backend: BlackboardBackend) -> Result<ResumePaths> {
    if !resume.exists() {
        bail!("--resume path '{}' does not exist", resume.display());
    }
    let (session_dir, log_path) = if resume.is_dir() {
        let dir = std::fs::canonicalize(resume).unwrap_or_else(|_| resume.to_path_buf());
        let log = dir.join("events.jsonl");
        if !log.is_file() {
            bail!("--resume directory '{}' does not contain events.jsonl", dir.display());
        }
        (dir, log)
    } else if resume.is_file() {
        let log = std::fs::canonicalize(resume).unwrap_or_else(|_| resume.to_path_buf());
        let dir = match explicit_session_dir {
            Some(explicit) => {
                std::fs::create_dir_all(explicit)?;
                std::fs::canonicalize(explicit).unwrap_or_else(|_| explicit.to_path_buf())
            }
            None => log.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
                .ok_or_else(|| anyhow::anyhow!("cannot derive session dir from '{}'", log.display()))?,
        };
        (dir, log)
    } else {
        bail!("--resume path '{}' is neither a directory nor a regular file", resume.display());
    };
    let env_bb_path = std::env::var_os("QIOQIO_BLACKBOARD_PATH").map(PathBuf::from);
    let raw_bb = crate::wiring::resolve_blackboard_path(env_bb_path, &session_dir, bb_backend);
    let bb_path = if raw_bb.is_relative() { std::env::current_dir()?.join(raw_bb) } else { raw_bb };
    Ok(ResumePaths { session_dir, log_path, bb_path })
}

pub(crate) fn resolve_session_paths(
    workspace_root: &Path,
    session_id: &SessionId,
    explicit_session_dir: Option<&Path>,
    resume: Option<&Path>,
    bb_backend: BlackboardBackend,
) -> Result<(PathBuf, PathBuf, PathBuf, bool)> {
    if let Some(resume_path) = resume {
        let rp = resolve_resume_paths(resume_path, explicit_session_dir, bb_backend)?;
        return Ok((rp.session_dir, rp.log_path, rp.bb_path, true));
    }
    let raw_dir = explicit_session_dir.map(Path::to_path_buf).unwrap_or_else(|| {
        workspace_root.join(".qioqio").join("sessions").join(session_id.as_str())
    });
    std::fs::create_dir_all(&raw_dir)?;
    let dir = std::fs::canonicalize(&raw_dir).unwrap_or(raw_dir);
    let env_bb = std::env::var_os("QIOQIO_BLACKBOARD_PATH").map(PathBuf::from);
    let raw_bb = crate::wiring::resolve_blackboard_path(env_bb, &dir, bb_backend);
    let bb = if raw_bb.is_relative() { std::env::current_dir()?.join(raw_bb) } else { raw_bb };
    Ok((dir.clone(), dir.join("events.jsonl"), bb, false))
}

pub async fn validate_event_log_integrity(event_log: &dyn EventLog, log_path: &Path) -> Result<()> {
    let all = event_log.all_events().await?;
    let id_set: HashSet<&str> = all.iter().map(|e| e.id.as_str()).collect();
    for ev in &all {
        if let Some(pid) = &ev.parent_id && !id_set.contains(pid.as_str()) {
            bail!("corrupt event log '{}': event '{}' references dangling parent_id '{}'", log_path.display(), ev.id, pid);
        }
    }
    Ok(())
}

pub fn sanitize_unpaired_tool_calls(messages: &mut Vec<ChatMessage>) {
    let mut sanitized = Vec::with_capacity(messages.len());
    let mut i = 0;
    while i < messages.len() {
        let msg = messages[i].clone();
        if msg.role == Role::Assistant && !msg.tool_calls.is_empty() {
            let expected = msg.tool_calls.clone();
            sanitized.push(msg);
            i += 1;
            let mut seen_ids: HashSet<ToolCallId> = HashSet::new();
            while i < messages.len() && messages[i].role == Role::Tool {
                if let Some(cid) = &messages[i].tool_call_id { seen_ids.insert(cid.clone()); }
                sanitized.push(messages[i].clone());
                i += 1;
            }
            for tc in expected {
                if !seen_ids.contains(&tc.call_id) {
                    sanitized.push(ChatMessage::tool_result(tc.call_id, tc.name, "[cancelled before tool completion]"));
                }
            }
        } else {
            sanitized.push(msg);
            i += 1;
        }
    }
    *messages = sanitized;
}

fn push_message_from_payload(payload: &EventPayload, rebuilt: &mut Vec<ChatMessage>) {
    match payload {
        EventPayload::UserInput { content, .. } | EventPayload::SteeringInject { content, .. } => {
            rebuilt.push(ChatMessage::user(content.clone()));
        }
        EventPayload::ModelResponse { content, tool_calls, .. } => {
            if tool_calls.is_empty() {
                rebuilt.push(ChatMessage::assistant(content.clone()));
            } else {
                rebuilt.push(ChatMessage::assistant_tool_calls(content.clone(), tool_calls.clone()));
            }
        }
        EventPayload::ToolResult { call_id, tool_name, output, .. } => {
            rebuilt.push(ChatMessage::tool_result(call_id.clone(), tool_name.clone(), output.content.clone()));
        }
        _ => {}
    }
}

pub fn rebuild_messages_from_lineage(lineage: &[EventEnvelope], pinned_constraints: &[String]) -> Vec<ChatMessage> {
    let mut rebuilt = Vec::new();
    for (idx, env) in lineage.iter().enumerate() {
        match &env.payload {
            EventPayload::CompactionCheckpoint { summary, pruned_up_to, kept_messages, .. } => {
                rebuilt.clear();
                rebuilt.push(ChatMessage::system(format!("Compaction summary:\n{summary}")));
                if !kept_messages.is_empty() {
                    rebuilt.extend(kept_messages.iter().cloned());
                } else if let Some(pruned_idx) = lineage[..idx].iter().position(|e| &e.id == pruned_up_to) {
                    for kept_env in &lineage[pruned_idx + 1..idx] {
                        push_message_from_payload(&kept_env.payload, &mut rebuilt);
                    }
                }
            }
            other => push_message_from_payload(other, &mut rebuilt),
        }
    }
    if !pinned_constraints.is_empty() && !rebuilt.is_empty() {
        rebuilt.insert(0, ChatMessage::system(format!("Pinned constraints:\n{}", pinned_constraints.join("\n"))));
    }
    sanitize_unpaired_tool_calls(&mut rebuilt);
    rebuilt
}

pub(crate) fn format_external_history_prompt(history: &[ChatMessage], prompt: &str) -> String {
    if history.is_empty() {
        return prompt.to_owned();
    }
    let mut lines = vec!["[Conversation History]".to_owned()];
    for msg in history {
        let label = match msg.role {
            Role::System => "System",
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => msg.tool_name.as_deref().unwrap_or("Tool"),
        };
        if !msg.content.trim().is_empty() {
            lines.push(format!("{label}: {}", msg.content.trim()));
        }
    }
    format!("{}\n\n[Current Request]\n{prompt}", lines.join("\n"))
}

pub struct RestoredSessionState {
    pub active_history: Vec<ChatMessage>,
    pub transcript: Vec<TranscriptEntry>,
    pub metrics: SessionMetrics,
    pub head_event_id: Option<EventId>,
}

pub async fn restore_session_from_log(
    event_log: &dyn EventLog,
    session: &dyn SessionState,
    profile_id: &str,
    role: &str,
    default_model: &str,
) -> Result<RestoredSessionState> {
    let head_event_id = event_log.head().await?;
    let lineage = match &head_event_id {
        Some(hid) => event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    for env in &lineage {
        match &env.payload {
            EventPayload::UserInput { content, .. } | EventPayload::SteeringInject { content, .. } => {
                for line in content.lines().map(str::trim).filter(|l| l.starts_with("[PINNED]")) {
                    session.pin_constraint(line.to_owned()).await?;
                }
            }
            EventPayload::ModelResponse { usage, .. } => {
                session.increment_step().await?;
                session.record_usage(usage).await?;
            }
            _ => {}
        }
    }
    let pinned = session.pinned_constraints().await;
    Ok(RestoredSessionState {
        active_history: rebuild_messages_from_lineage(&lineage, &pinned),
        transcript: build_transcript_from_lineage(&lineage),
        metrics: compute_lineage_metrics(&lineage, profile_id, role, default_model),
        head_event_id,
    })
}

pub async fn sync_history_after_turn(
    event_log: &dyn EventLog,
    session: &dyn SessionState,
    active_history: &Arc<RwLock<Vec<ChatMessage>>>,
) -> Result<Option<EventId>> {
    let head = event_log.head().await?;
    let lineage = match &head {
        Some(hid) => event_log.lineage(hid).await?,
        None => Vec::new(),
    };
    let pinned = session.pinned_constraints().await;
    *active_history.write().await = rebuild_messages_from_lineage(&lineage, &pinned);
    Ok(head)
}

fn summarize_event_payload(payload: &EventPayload) -> String {
    let preview = |s: &str| -> String {
        let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut out: String = one.chars().take(48).collect();
        if one.chars().count() > 48 { out.push_str("..."); }
        out
    };
    match payload {
        EventPayload::UserInput { content, .. } => format!("user: \"{}\"", preview(content)),
        EventPayload::SteeringInject { content, .. } => format!("steering: \"{}\"", preview(content)),
        EventPayload::ModelRequest { model, .. } => format!("model_req({model})"),
        EventPayload::ModelResponse { content, tool_calls, .. } => {
            if tool_calls.is_empty() { format!("assistant: \"{}\"", preview(content)) }
            else { format!("assistant_tools({})", tool_calls.len()) }
        }
        EventPayload::ToolCall { tool_name, .. } => format!("tool_call({tool_name})"),
        EventPayload::ToolResult { tool_name, output, duration_ms, .. } => {
            format!("tool_result({tool_name}, {}, {duration_ms}ms)", if output.is_error { "err" } else { "ok" })
        }
        EventPayload::HookDecision { plugin_id, decision, .. } => format!("hook({plugin_id}:{decision})"),
        EventPayload::ExternalAgentOutput { executor_id, content, .. } => format!("ext({executor_id}): \"{}\"", preview(content)),
        EventPayload::BlackboardMutation { op, key, .. } => format!("bb({op:?}:{key})"),
        EventPayload::CompactionCheckpoint { .. } => "compaction_checkpoint".to_owned(),
        EventPayload::VerificationResult { verifier, passed, .. } => format!("verify({verifier}:passed={passed})"),
    }
}

pub fn format_event_tree(events: &[EventEnvelope], head: Option<&EventId>) -> String {
    if events.is_empty() {
        return "Event tree is empty (no events recorded yet).".to_owned();
    }
    let by_id: HashMap<&str, &EventEnvelope> = events.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut active_ids: HashSet<&str> = HashSet::new();
    let mut cursor = head.map(EventId::as_str);
    while let Some(id) = cursor {
        if !active_ids.insert(id) { break; }
        cursor = by_id.get(id).and_then(|ev| ev.parent_id.as_ref().map(EventId::as_str));
    }
    let (mut roots, mut children): (Vec<&EventEnvelope>, HashMap<&str, Vec<&EventEnvelope>>) = (Vec::new(), HashMap::new());
    for ev in events {
        match &ev.parent_id {
            Some(pid) if by_id.contains_key(pid.as_str()) => children.entry(pid.as_str()).or_default().push(ev),
            _ => roots.push(ev),
        }
    }
    let mut lines = vec![format!("Event tree ({} events, head={}):", events.len(), head.map(EventId::as_str).unwrap_or("<none>"))];

    #[allow(clippy::too_many_arguments)]
    fn render_node<'a>(
        ev: &'a EventEnvelope, prefix: &str, is_root: bool, is_last: bool,
        head: Option<&EventId>, active_ids: &HashSet<&str>,
        children: &HashMap<&str, Vec<&'a EventEnvelope>>, lines: &mut Vec<String>,
    ) {
        let connector = if is_root { "" } else if is_last { "└─ " } else { "├─ " };
        let marker = if head.is_some_and(|h| h == &ev.id) { " [HEAD]" } else if active_ids.contains(ev.id.as_str()) { " *" } else { "" };
        lines.push(format!("{prefix}{connector}{}{} [{}] {}", ev.id, marker, ev.agent_id, summarize_event_payload(&ev.payload)));
        if let Some(kids) = children.get(ev.id.as_str()) {
            let child_prefix = if is_root { String::new() } else if is_last { format!("{prefix}   ") } else { format!("{prefix}│  ") };
            for (idx, kid) in kids.iter().enumerate() {
                render_node(kid, &child_prefix, false, idx + 1 == kids.len(), head, active_ids, children, lines);
            }
        }
    }

    for (idx, root) in roots.iter().enumerate() {
        render_node(root, "", true, idx + 1 == roots.len(), head, &active_ids, &children, &mut lines);
    }
    lines.join("\n")
}

pub fn resolve_event_id(events: &[EventEnvelope], raw_target: &str) -> Result<EventId> {
    let target = raw_target.trim();
    if target.is_empty() { bail!("event id must not be empty"); }
    if let Some(exact) = events.iter().find(|e| e.id.as_str() == target) {
        return Ok(exact.id.clone());
    }
    if target.len() < 6 {
        bail!("event id '{target}' not found (prefix lookup requires at least 6 characters)");
    }
    let matches: Vec<&EventEnvelope> = events.iter().filter(|e| e.id.as_str().starts_with(target)).collect();
    match matches.len() {
        0 => bail!("event id '{target}' not found in event log"),
        1 => Ok(matches[0].id.clone()),
        n => bail!("ambiguous event id prefix '{target}' matches {n} events; provide a longer prefix"),
    }
}

pub struct RollbackResult {
    pub target_id: EventId,
    pub entries: Vec<TranscriptEntry>,
    pub metrics: SessionMetrics,
}

pub async fn rollback_session_tree(
    session: &dyn SessionState,
    active_history: &Arc<RwLock<Vec<ChatMessage>>>,
    raw_target: &str,
    profile_id: &str,
    role: &str,
    default_model: &str,
) -> Result<RollbackResult> {
    let all = session.event_log().all_events().await?;
    let target_id = resolve_event_id(&all, raw_target)?;
    let mut rebuilt = TreeRollbackHelper::rollback_and_rebuild_messages(session, &target_id)
        .await
        .with_context(|| format!("rollback event log to '{target_id}'"))?;
    sanitize_unpaired_tool_calls(&mut rebuilt);
    *active_history.write().await = rebuilt;
    let lineage = session.event_log().lineage(&target_id).await?;
    Ok(RollbackResult {
        target_id,
        entries: build_transcript_from_lineage(&lineage),
        metrics: compute_lineage_metrics(&lineage, profile_id, role, default_model),
    })
}
