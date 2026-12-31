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
    SessionState, TokenUsage, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput,
    WorktreeMergeQueue,
};
use qioqio_plugins::m05_context_hygiene::TreeRollbackHelper;
use qioqio_plugins::m06_sandbox_isolation::{
    PLUGIN_ID as M06_PLUGIN_ID, SandboxIsolationConfig, SandboxIsolationPlugin, SandboxStatus,
};
use qioqio_plugins::m10_safety_guard::HitlApprover;
use qioqio_profiles::BlackboardBackend;
use qioqio_sandbox::{BlockedNetEvent, SandboxMode, ScopedNetProxy};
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
        EventPayload::SteeringInject { content, source } => {
            if qioqio_core::is_plugin_context_source(source) {
                return None;
            }
            (
                TranscriptKind::Steering {
                    source: source.clone(),
                },
                content.clone(),
            )
        }
        EventPayload::ModelRequest { .. } => return None,
        EventPayload::ModelResponse { model, content, reasoning_content, tool_calls, .. } => {
            if content.trim().is_empty() && !tool_calls.is_empty() {
                return None;
            }
            (TranscriptKind::Assistant { model: model.clone(), reasoning: reasoning_content.clone() }, content.clone())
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
        EventPayload::ExternalAgentOutput { stream, .. }
            if matches!(stream.as_str(), "subagent_progress" | "subagent_settled") => return None,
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

    async fn before_agent(&self, ctx: &PluginContext, _start: &mut AgentStartContext) -> CoreResult<HookDecision> {
        let seeded_in_engine = ctx
            .metadata
            .get(qioqio_adapters::INITIAL_MESSAGES_SEEDED_KEY)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let len = if seeded_in_engine {
            0
        } else {
            self.active_history.read().await.len()
        };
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

    /// Attaches the interactive HITL approver so denylist hits escalate to the
    /// user instead of failing hard (guard tier only).
    pub(crate) fn with_hitl(mut self, hitl: Arc<dyn HitlApprover>) -> Self {
        self.inner.set_hitl(hitl);
        self
    }

    /// Hot-switches the sandbox tier (`/sandbox ws|strict|off`).
    pub(crate) fn set_sandbox_mode(&self, mode: SandboxMode) -> SandboxStatus {
        self.inner.set_mode(mode)
    }

    /// Toggles the cross-workspace write reminder live (`/sandbox cross-warn on|off`).
    pub(crate) fn set_cross_workspace_write_prompt(&self, enabled: bool) -> CoreResult<SandboxStatus> {
        Ok(self.inner.set_cross_workspace_write_prompt(enabled))
    }

    /// Adds an external directory to the session whitelist (`/sandbox allow <path>`).
    pub(crate) fn allow_session_path(&self, path: &Path) -> CoreResult<PathBuf> {
        self.inner.allow_session_path(path)
    }

    /// Snapshot for `/sandbox` display and the HUD badge.
    pub(crate) fn sandbox_status(&self) -> SandboxStatus {
        self.inner.sandbox_status()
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
        if matches!(self.sandbox_status().mode, SandboxMode::Off) {
            return Ok(HookDecision::Continue);
        }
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
        let raw_log = dir.join("events.jsonl");
        if !raw_log.is_file() {
            bail!("--resume directory '{}' does not contain events.jsonl", dir.display());
        }
        let log = qioqio_core::canonical_event_log_path(&raw_log, false)?;
        let canonical_dir = log
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or(dir);
        (canonical_dir, log)
    } else if resume.is_file() {
        let log = qioqio_core::canonical_event_log_path(resume, false)?;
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
    let raw_log = dir.join("events.jsonl");
    let log_path = qioqio_core::canonical_event_log_path(&raw_log, true)?;
    let env_bb = std::env::var_os("QIOQIO_BLACKBOARD_PATH").map(PathBuf::from);
    let raw_bb = crate::wiring::resolve_blackboard_path(env_bb, &dir, bb_backend);
    let bb = if raw_bb.is_relative() { std::env::current_dir()?.join(raw_bb) } else { raw_bb };
    Ok((dir, log_path, bb, false))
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
            let mut expected = msg.tool_calls.clone();
            sanitized.push(msg);
            i += 1;
            while i < messages.len() && messages[i].role == Role::Tool {
                if let Some(position) = expected.iter().position(|call| {
                    messages[i].tool_call_id.as_ref() == Some(&call.call_id)
                }) {
                    expected.remove(position);
                    sanitized.push(messages[i].clone());
                }
                i += 1;
            }
            for tc in expected {
                sanitized.push(ChatMessage::tool_result(tc.call_id, tc.name, tool_closure::CANCELLED_TOOL));
            }
        } else {
            if msg.role != Role::Tool {
                sanitized.push(msg);
            }
            i += 1;
        }
    }
    *messages = sanitized;
}

fn push_message_from_payload(payload: &EventPayload, rebuilt: &mut Vec<ChatMessage>) {
    match payload {
        EventPayload::UserInput { content, .. } => {
            rebuilt.push(ChatMessage::user(content.clone()));
        }
        EventPayload::SteeringInject { content, source } => {
            if qioqio_core::is_plugin_context_source(source) {
                rebuilt.push(ChatMessage::persisted_plugin_context(
                    source.clone(),
                    content.clone(),
                ));
            } else {
                rebuilt.push(ChatMessage::user(content.clone()));
            }
        }
        EventPayload::ModelResponse {
            content,
            reasoning_content,
            tool_calls,
            opaque_state,
            ..
        } => {
            let mut msg = if tool_calls.is_empty() {
                ChatMessage::assistant(content.clone())
            } else {
                ChatMessage::assistant_tool_calls(content.clone(), tool_calls.clone())
            };
            msg.reasoning_content = reasoning_content.clone();
            msg.opaque_state = opaque_state.clone();
            rebuilt.push(msg);
        }
        EventPayload::ToolResult { call_id, tool_name, output, .. }
            if output.metadata.get("after_model_rejected") != Some(&serde_json::Value::Bool(true)) =>
        {
            rebuilt.push(ChatMessage::tool_result(call_id.clone(), tool_name.clone(), output.content.clone()));
        }
        EventPayload::ExternalAgentOutput {
            stream,
            content,
            is_final: true,
            ..
        } if stream == "stdout" && !content.trim().is_empty() => {
            rebuilt.push(ChatMessage::assistant(content.clone()));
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
                rebuilt.push(ChatMessage::system(
                    qioqio_core::format_compaction_summary_message(summary),
                ));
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
    for msg in &mut rebuilt {
        if msg.role == Role::Assistant {
            qioqio_core::sanitize_assistant_truncation_contamination(
                &mut msg.content,
                &mut msg.tool_calls,
            );
        }
    }
    sanitize_unpaired_tool_calls(&mut rebuilt);
    rebuilt
}

pub fn format_external_history_prompt(history: &[ChatMessage], prompt: &str) -> String {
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

mod restore;
mod tool_closure;

pub(crate) use tool_closure::close_interrupted_tools;

pub use restore::{
    RestoredSessionState, RollbackResult, StepCheckpoint, fork_lineage_prefix_to_log,
    format_event_tree, list_step_checkpoints, resolve_checkpoint_target, resolve_event_id,
    restore_session_from_log, rollback_session_tree, sync_history_after_turn,
};
