use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;

use crate::error::{CoreError, CoreResult};
use crate::event::{EventEnvelope, EventPayload};
use crate::executor::{AgentRunOutcome, AgentTask, ExecutionContext, RunTermination};
use crate::model::{
    ChatMessage, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStreamChunk,
    ModelStreamUpdate, Role, ToolCallSpec, ToolSpec, last_real_user_message_index,
};
use crate::plugin::{
    AgentStartContext, CompactContext, HookDecision, ModelHookContext, PluginContext,
    PluginManager, StopContext, StopVerdict, format_compaction_summary_message,
};
use crate::session::{SessionState, SessionStatus, SteeringMessage};
use crate::tool::{
    DefaultToolDispatcher, ToolContext, ToolDispatcher, ToolOutput, ToolRegistry, ToolResult,
    ToolRunner,
};
use crate::types::{EventId, ExecutorKind, HookStage, TokenUsage, ToolCallId, fnv1a_hex};

/// Metadata key propagated from `AgentTask::metadata` into `EventPayload::UserInput::metadata`
/// so frontends can anchor a persisted `UserInput` event to its client message ID.
pub const USER_INPUT_CLIENT_MSG_ID_KEY: &str = "client_msg_id";
/// Metadata key propagated into `EventPayload::UserInput::metadata` for multi-agent room turns,
/// recording the global `room_feed.jsonl` logical clock (`seq`) associated with that turn.
pub const USER_INPUT_ROOM_FEED_SEQ_KEY: &str = "room_feed_seq";
/// Metadata key propagated into `EventPayload::UserInput::metadata` for request correlation.
pub const USER_INPUT_REQUEST_ID_KEY: &str = "request_id";

/// Extracts typed user-input anchor keys from `task_metadata` for persistence into
/// `EventPayload::UserInput::metadata`.
#[must_use]
pub fn extract_user_input_anchor_metadata(
    task_metadata: &BTreeMap<String, serde_json::Value>,
) -> BTreeMap<String, serde_json::Value> {
    let mut out = BTreeMap::new();
    for key in [
        USER_INPUT_CLIENT_MSG_ID_KEY,
        USER_INPUT_ROOM_FEED_SEQ_KEY,
        USER_INPUT_REQUEST_ID_KEY,
    ] {
        if let Some(val) = task_metadata.get(key) {
            out.insert(key.to_owned(), val.clone());
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineConfig {
    pub compaction_message_threshold: Option<usize>,
    /// Compact when estimated input exceeds this budget, independently of message count.
    pub compaction_token_threshold: Option<u64>,
    pub compaction_keep_recent: usize,
    pub compaction_target_tokens: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            compaction_message_threshold: None,
            compaction_token_threshold: None,
            compaction_keep_recent: 6,
            compaction_target_tokens: 4000,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactionTrigger {
    Manual,
    MessageCount,
    TokenBudget,
    ReactiveOverflow { keep_recent_override: usize },
}

/// Transport-neutral check for provider context-overflow / `413 Prompt Too Long` rejections
/// that can be recovered via one reactive compaction pass and transparent request retry.
fn is_prompt_too_long_error(err: &CoreError) -> bool {
    let CoreError::Model(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    // Never misclassify rate-limit / quota rejections (e.g. "429 ... retry after 413 ms").
    if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
    {
        return false;
    }
    const MARKERS: &[&str] = &[
        "context_length_exceeded",
        "context length",
        "context window",
        "context limit",
        "context size",
        "maximum context",
        "max context",
        "prompt is too long",
        "prompt too long",
        "too many tokens",
        "exceeds the context",
        "payload too large",
        "request entity too large",
        "http 413",
        "status 413",
        "status: 413",
        "status=413",
        "code 413",
        "code: 413",
        "(413)",
        "413 payload",
        "413 request",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

/// Argument sentinel written by `qioqio-llm`'s output-ceiling handler when a tool call was
/// truncated mid-JSON so the engine never executes partial arguments.
pub const TRUNCATED_TOOL_ARG_KEY: &str = "__qioqio_output_truncated";
pub const MALFORMED_TOOL_ARG_KEY: &str = "__qioqio_malformed_tool_arguments";
pub const SALVAGE_CAPPED_ARG_KEY: &str = "__qioqio_salvage_capped";
/// Synthetic prefix prepended by `qioqio-llm`'s output-ceiling handler on truncated tool turns.
pub const OUTPUT_CEILING_TRUNCATED_PREFIX: &str = "[output_ceiling:truncated]";
pub const MALFORMED_TOOL_ARGS_PREFIX: &str = "[malformed_tool_arguments]";
pub const SALVAGE_CAPPED_PREFIX: &str = "[reasoning_guard_salvage_capped]";
/// Maximum consecutive truncated or placeholder-imitated tool steps before aborting the loop.
const MAX_CONSECUTIVE_TRUNCATED_TOOL_STEPS: usize = 3;

/// Returns `true` when any tool call carries a synthetic harness placeholder key.
pub fn has_truncated_sentinel_call(calls: &[ToolCallSpec]) -> bool {
    calls.iter().any(|c| {
        c.arguments.get(TRUNCATED_TOOL_ARG_KEY).is_some()
            || c.arguments.get(MALFORMED_TOOL_ARG_KEY).is_some()
            || c.arguments.get(SALVAGE_CAPPED_ARG_KEY).is_some()
    })
}

/// Scrubs synthetic harness hints and placeholder arguments from an assistant message before it
/// enters LLM conversation history, preventing models from learning to imitate them.
pub fn sanitize_assistant_truncation_contamination(
    content: &mut String,
    tool_calls: &mut [ToolCallSpec],
) {
    let trimmed = content.trim_start();
    if trimmed.starts_with(OUTPUT_CEILING_TRUNCATED_PREFIX)
        || trimmed.starts_with(MALFORMED_TOOL_ARGS_PREFIX)
        || trimmed.starts_with(SALVAGE_CAPPED_PREFIX)
    {
        content.clear();
    }
    for call in tool_calls.iter_mut() {
        if call.arguments.get(TRUNCATED_TOOL_ARG_KEY).is_some()
            || call.arguments.get(MALFORMED_TOOL_ARG_KEY).is_some()
            || call.arguments.get(SALVAGE_CAPPED_ARG_KEY).is_some()
        {
            call.arguments = serde_json::json!({});
        }
    }
}

/// Estimate prompt tokens without a model-specific tokenizer. The same estimate is used
/// by the engine's compaction gate and the provider's output headroom clamp.
pub fn estimate_input_tokens<'a>(
    static_system_prefix: &str,
    messages: &[ChatMessage],
    tools: impl IntoIterator<Item = &'a ToolSpec>,
) -> u64 {
    let mut units = 4 + text_token_units(static_system_prefix) + message_token_units(messages);
    for tool in tools {
        units += 8
            + text_token_units(&tool.name)
            + text_token_units(&tool.description)
            + json_token_units(&tool.parameters_schema);
    }
    units.div_ceil(4)
}

// Quarter-token units. Punctuation and digits in code/JSON are usually denser than
// prose; three-byte scalars cover most CJK text, and supplementary scalars often split.
fn text_token_units(text: &str) -> u64 {
    text.chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | ' ' => 1,
            '\0'..='\u{7f}' => 2,
            '\u{80}'..='\u{7ff}' => 3,
            '\u{800}'..='\u{ffff}' => 4,
            _ => 8,
        })
        .sum()
}

fn json_token_units(value: &impl serde::Serialize) -> u64 {
    serde_json::to_string(value)
        .map(|json| text_token_units(&json))
        .unwrap_or_default()
}

fn single_message_token_units(message: &ChatMessage, include_reasoning: bool) -> u64 {
    let reasoning = if include_reasoning {
        message.reasoning_content.as_deref()
    } else {
        None
    };
    let mut units = 4 + text_token_units(&message.content);
    for text in [
        reasoning,
        message.tool_name.as_deref(),
        message.tool_call_id.as_ref().map(ToolCallId::as_str),
    ]
    .into_iter()
    .flatten()
    {
        units += text_token_units(text);
    }
    for call in &message.tool_calls {
        units += 4
            + text_token_units(call.call_id.as_str())
            + text_token_units(&call.name)
            + json_token_units(&call.arguments);
    }
    units
}

fn message_token_units(messages: &[ChatMessage]) -> u64 {
    let last_real_user = last_real_user_message_index(messages);
    messages
        .iter()
        .enumerate()
        .map(|(idx, message)| {
            let include_reasoning =
                last_real_user.is_none_or(|u| idx >= u) || message.has_thought_signature();
            single_message_token_units(message, include_reasoning)
        })
        .sum()
}

/// Estimates token units of a kept compaction tail after stripping unsigned `reasoning_content`.
fn sanitized_tail_token_units(tail: &[ChatMessage]) -> u64 {
    tail.iter()
        .map(|message| single_message_token_units(message, message.has_thought_signature()))
        .sum()
}

/// Finds the next valid split index strictly after `start` (keeping at least one final atomic
/// message/tool-result group) without orphaning `Role::Tool` or `plugin_context:*` messages.
fn next_atomic_split_boundary(messages: &[ChatMessage], start: usize) -> Option<usize> {
    (start.saturating_add(1)..messages.len()).find(|&idx| {
        let msg = &messages[idx];
        msg.role != Role::Tool && msg.plugin_context_source().is_none()
    })
}

pub struct HarnessEngine {
    llm: Arc<dyn LlmProvider>,
    plugins: Arc<PluginManager>,
    tool_registry: Arc<RwLock<ToolRegistry>>,
    tool_dispatcher: Arc<dyn ToolDispatcher>,
    config: EngineConfig,
}

#[derive(Clone)]
struct WrappedToolRunner {
    plugins: Arc<PluginManager>,
    plugin_ctx: PluginContext,
    tool_registry: Arc<RwLock<ToolRegistry>>,
}

#[async_trait]
impl ToolRunner for WrappedToolRunner {
    fn is_concurrency_safe(&self, tool_name: &str) -> bool {
        let guard = match self.tool_registry.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.is_concurrency_safe(tool_name)
    }

    async fn run_tool(&self, call: ToolCallSpec, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let registry = Arc::clone(&self.tool_registry);
        self.plugins
            .dispatch_tool_call(&self.plugin_ctx, ctx, call, move |c| {
                let reg = Arc::clone(&registry);
                Box::pin(async move {
                    let tool_opt = {
                        let guard = reg.read().map_err(|_| {
                            CoreError::InvalidState("tool registry lock poisoned".to_owned())
                        })?;
                        guard.get(&c.name)
                    };
                    match tool_opt {
                        Some(tool) => tool.execute(c.arguments, ctx).await,
                        None => Ok(ToolOutput::err(format!("unknown tool: {}", c.name))),
                    }
                })
            })
            .await
    }
}

impl HarnessEngine {
    pub fn new(
        llm: Arc<dyn LlmProvider>,
        plugins: Arc<PluginManager>,
        tool_registry: Arc<RwLock<ToolRegistry>>,
        tool_dispatcher: Arc<dyn ToolDispatcher>,
    ) -> Self {
        Self {
            llm,
            plugins,
            tool_registry,
            tool_dispatcher,
            config: EngineConfig::default(),
        }
    }

    pub fn with_default_dispatcher(
        llm: Arc<dyn LlmProvider>,
        plugins: Arc<PluginManager>,
        tool_registry: Arc<RwLock<ToolRegistry>>,
    ) -> Self {
        Self::new(
            llm,
            plugins,
            tool_registry,
            Arc::new(DefaultToolDispatcher),
        )
    }

    pub fn with_config(mut self, config: EngineConfig) -> Self {
        self.config = config;
        self
    }

    pub async fn compact_messages(
        &self,
        plugin_ctx: &PluginContext,
        session: &dyn SessionState,
        messages: &mut Vec<ChatMessage>,
    ) -> CoreResult<()> {
        let _ = self
            .compact_messages_inner(
                plugin_ctx,
                session,
                messages,
                CompactionTrigger::Manual,
                None,
            )
            .await?;
        Ok(())
    }

    /// Executes authoritative L2 compaction with optional logical `request_id` idempotency.
    ///
    /// If a `CompactionCheckpoint` carrying the same `request_id` is already committed on the
    /// active lineage, returns `(Some(existing_event_id), true)` and aligns `messages` without
    /// appending a duplicate checkpoint.
    pub async fn compact_messages_with_request_id(
        &self,
        plugin_ctx: &PluginContext,
        session: &dyn SessionState,
        messages: &mut Vec<ChatMessage>,
        request_id: Option<String>,
    ) -> CoreResult<(Option<EventId>, bool)> {
        self.compact_messages_inner(
            plugin_ctx,
            session,
            messages,
            CompactionTrigger::Manual,
            request_id,
        )
        .await
    }

    async fn compact_messages_inner(
        &self,
        plugin_ctx: &PluginContext,
        session: &dyn SessionState,
        messages: &mut Vec<ChatMessage>,
        trigger: CompactionTrigger,
        request_id: Option<String>,
    ) -> CoreResult<(Option<EventId>, bool)> {
        // Idempotent retry check: if the exact logical request_id is already committed on the
        // active lineage, return that existing checkpoint instead of compacting a second time.
        if let Some(ref req_id) = request_id
            && !req_id.trim().is_empty()
            && let Some(head_id) = session.head_event().await?
        {
            let lineage = plugin_ctx.event_log.lineage(&head_id).await?;
            if let Some(existing) = lineage.iter().rev().find(|ev| {
                matches!(
                    &ev.payload,
                    EventPayload::CompactionCheckpoint {
                        request_id: Some(existing_rid),
                        ..
                    } if existing_rid == req_id
                )
            }) && let EventPayload::CompactionCheckpoint {
                summary,
                kept_messages,
                ..
            } = &existing.payload
            {
                if existing.id == head_id {
                    let pinned = session.pinned_constraints().await;
                    let mut rebuilt = Vec::with_capacity(
                        usize::from(!pinned.is_empty()) + 1 + kept_messages.len(),
                    );
                    if !pinned.is_empty() {
                        rebuilt.push(ChatMessage::system(format!(
                            "Pinned constraints:\n{}",
                            pinned.join("\n")
                        )));
                    }
                    rebuilt.push(ChatMessage::system(format_compaction_summary_message(
                        summary,
                    )));
                    rebuilt.extend(kept_messages.iter().cloned());
                    *messages = rebuilt;
                }
                return Ok((Some(existing.id.clone()), true));
            }
        }

        let keep_recent = match trigger {
            CompactionTrigger::TokenBudget => self.config.compaction_keep_recent.max(1),
            CompactionTrigger::ReactiveOverflow {
                keep_recent_override,
            } => keep_recent_override.max(1),
            _ => self.config.compaction_keep_recent,
        }
        .min(messages.len());
        let mut split_at = messages.len().saturating_sub(keep_recent);
        while split_at > 0
            && messages
                .get(split_at)
                .is_some_and(|m| m.role == Role::Tool || m.plugin_context_source().is_some())
        {
            split_at -= 1;
        }
        // When compacting for TokenBudget, tighten the kept tail if the tail alone would leave
        // post-compaction context near/above threshold (leaving at least the last atomic group).
        if trigger == CompactionTrigger::TokenBudget
            && let Some(threshold) = self.config.compaction_token_threshold
        {
            let tail_budget_units = threshold.saturating_mul(3);
            while sanitized_tail_token_units(&messages[split_at..]) > tail_budget_units {
                let Some(next) = next_atomic_split_boundary(messages, split_at) else {
                    break;
                };
                split_at = next;
            }
        }
        let is_budget_or_overflow = matches!(
            trigger,
            CompactionTrigger::TokenBudget | CompactionTrigger::ReactiveOverflow { .. }
        );
        if split_at == 0
            || (is_budget_or_overflow
                && messages[..split_at].iter().all(|m| m.role == Role::System))
        {
            return Ok((None, false));
        }

        let pinned_constraints = session.pinned_constraints().await;
        let retained_len = messages.len().saturating_sub(split_at);
        let min_projected_len =
            usize::from(!pinned_constraints.is_empty()) + 1 + retained_len;
        if trigger == CompactionTrigger::MessageCount && min_projected_len >= messages.len() {
            return Ok((None, false));
        }

        let head_id = session.head_event().await?;
        let mut compact_ctx = CompactContext {
            pinned_constraints,
            // Pass ONLY the pruned prefix to `pre_compact` so `kept_messages` are never
            // redundantly summarized alongside their verbatim copies in the tail.
            messages: messages[..split_at].to_vec(),
            target_token_budget: self.config.compaction_target_tokens,
            compacted_summary: None,
            pruned_up_to: head_id,
            allow_semantic_llm: !matches!(trigger, CompactionTrigger::ReactiveOverflow { .. }),
        };

        let (plugin_id_opt, decision) = self
            .plugins
            .dispatch_pre_compact(plugin_ctx, &mut compact_ctx)
            .await?;

        if let HookDecision::Block { reason } = decision {
            let plugin_id = plugin_id_opt.unwrap_or_else(|| "unknown".to_owned());
            return Err(CoreError::HookBlocked {
                stage: HookStage::PreCompact,
                plugin_id,
                reason,
            });
        }

        let projected_len =
            usize::from(!compact_ctx.pinned_constraints.is_empty()) + 1 + retained_len;
        if trigger == CompactionTrigger::MessageCount && projected_len >= messages.len() {
            return Ok((None, false));
        }

        let summary = compact_ctx
            .compacted_summary
            .unwrap_or_else(|| format!("Compacted {split_at} earlier messages."));

        let mut projected = Vec::with_capacity(projected_len);
        if !compact_ctx.pinned_constraints.is_empty() {
            projected.push(ChatMessage::system(format!(
                "Pinned constraints:\n{}",
                compact_ctx.pinned_constraints.join("\n")
            )));
        }
        projected.push(ChatMessage::system(format_compaction_summary_message(
            &summary,
        )));
        let mut kept_messages = messages[split_at..].to_vec();
        for msg in &mut kept_messages {
            msg.strip_unsigned_reasoning();
        }
        let before_units = message_token_units(messages);
        let after_units = message_token_units(&projected) + message_token_units(&kept_messages);
        if trigger == CompactionTrigger::TokenBudget && after_units >= before_units {
            return Ok((None, false));
        }

        let pinned_hash = fnv1a_hex(compact_ctx.pinned_constraints.join("\n").as_bytes());
        let pruned_up_to = compact_ctx
            .pruned_up_to
            .unwrap_or_else(|| EventId::from_string("root"));

        let ckpt_id = session
            .append_event(EventEnvelope::new(
                None,
                plugin_ctx.agent_id.clone(),
                plugin_ctx.executor_kind.clone(),
                EventPayload::CompactionCheckpoint {
                    summary: summary.clone(),
                    pruned_up_to,
                    pinned_constraints_hash: pinned_hash,
                    kept_messages: kept_messages.clone(),
                    request_id,
                },
            ))
            .await?;

        // Verify the checkpoint actually became the committed active head before mutating active messages.
        let committed_head = session.head_event().await?;
        if committed_head.as_ref() != Some(&ckpt_id) {
            return Err(CoreError::Conflict(format!(
                "compaction checkpoint '{}' was not committed as active head (head={:?})",
                ckpt_id, committed_head
            )));
        }

        projected.extend(kept_messages);
        *messages = projected;
        Ok((Some(ckpt_id), false))
    }

    fn snapshot_tool_specs(&self) -> CoreResult<Vec<ToolSpec>> {
        let guard = self
            .tool_registry
            .read()
            .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?;
        Ok(guard.all_specs())
    }

    fn partition_tool_waves(&self, calls: Vec<ToolCallSpec>) -> CoreResult<Vec<Vec<ToolCallSpec>>> {
        let flags: Vec<(ToolCallSpec, bool)> = {
            let guard = self
                .tool_registry
                .read()
                .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?;
            calls
                .into_iter()
                .map(|c| {
                    let safe = guard.is_concurrency_safe(&c.name);
                    (c, safe)
                })
                .collect()
        };

        let mut waves: Vec<Vec<ToolCallSpec>> = Vec::new();
        let mut current_read_wave: Vec<ToolCallSpec> = Vec::new();

        for (call, safe) in flags {
            if safe {
                current_read_wave.push(call);
            } else {
                if !current_read_wave.is_empty() {
                    waves.push(std::mem::take(&mut current_read_wave));
                }
                waves.push(vec![call]);
            }
        }
        if !current_read_wave.is_empty() {
            waves.push(current_read_wave);
        }

        Ok(waves)
    }

    pub async fn run(&self, task: AgentTask, ctx: &ExecutionContext) -> CoreResult<AgentRunOutcome> {
        self.run_with_initial_messages(task, Vec::new(), ctx).await
    }

    /// Runs `task` starting from pre-existing active conversation history (`initial_messages`)
    /// so restored sessions participate accurately in token budgeting, pre-turn compaction,
    /// and reactive overflow compaction without re-appending historical events.
    pub async fn run_with_initial_messages(
        &self,
        task: AgentTask,
        initial_messages: Vec<ChatMessage>,
        ctx: &ExecutionContext,
    ) -> CoreResult<AgentRunOutcome> {
        match self.run_inner(task, initial_messages, ctx).await {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                let status = if matches!(err, CoreError::Cancelled) {
                    SessionStatus::Cancelled
                } else {
                    SessionStatus::Failed
                };
                let _ = ctx.session.set_status(status).await;
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn run_inner(
        &self,
        task: AgentTask,
        initial_messages: Vec<ChatMessage>,
        ctx: &ExecutionContext,
    ) -> CoreResult<AgentRunOutcome> {
        let executor_kind = ExecutorKind::Native;
        ctx.session.set_status(SessionStatus::Active).await?;
        ctx.session.set_budget_limits(task.budget).await?;

        let plugin_ctx = PluginContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            executor_kind: executor_kind.clone(),
            workspace_root: ctx.workspace_root.clone(),
            work_dir: ctx.work_dir.clone(),
            session: Arc::clone(&ctx.session),
            event_log: Arc::clone(&ctx.event_log),
            blackboard: Arc::clone(&ctx.blackboard),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            metadata: task.metadata.clone(),
        };

        let mut start_ctx = AgentStartContext {
            static_system_prefix: task.static_system_prefix.clone(),
            work_dir: ctx.work_dir.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            env: ctx.env.clone(),
            metadata: task.metadata.clone(),
        };

        match self
            .run_agent_loop(&task, initial_messages, ctx, &plugin_ctx, &mut start_ctx)
            .await
        {
            Ok(mut outcome) => {
                self.plugins
                    .dispatch_after_agent(&plugin_ctx, &mut outcome)
                    .await?;
                ctx.session
                    .set_status(if outcome.verified {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    })
                    .await?;
                Ok(outcome)
            }
            Err(err) => {
                let final_usage = ctx.session.budget_usage().await;
                let head_event_id = ctx.session.head_event().await.ok().flatten();
                let mut abort_outcome = AgentRunOutcome {
                    task_id: task.task_id,
                    agent_id: ctx.agent_id.clone(),
                    executor_kind,
                    final_output: String::new(),
                    steps: final_usage.steps,
                    usage: TokenUsage::default(),
                    head_event_id,
                    verified: false,
                    termination: if matches!(err, CoreError::Cancelled) {
                        RunTermination::Cancelled
                    } else {
                        RunTermination::Blocked {
                            reason: err.to_string(),
                        }
                    },
                };
                if let Err(after_err) = self
                    .plugins
                    .dispatch_after_agent(&plugin_ctx, &mut abort_outcome)
                    .await
                {
                    tracing::warn!(
                        session_id = %ctx.session_id,
                        agent_id = %ctx.agent_id,
                        error = %after_err,
                        "dispatch_after_agent failed during error cleanup"
                    );
                }
                Err(err)
            }
        }
    }

    async fn stream_model_call(
        &self,
        ctx: &ExecutionContext,
        plugin_ctx: &PluginContext,
        request_id: &EventId,
        req: LlmRequest,
    ) -> CoreResult<LlmResponse> {
        // Keep the entire stream inside wrap_model_call so wrappers still see
        // the terminal response/error. Each call to next owns its own preview.
        let preview_open = AtomicBool::new(false);
        let discard_preview = || {
            if preview_open.swap(false, Ordering::Relaxed) {
                ctx.observe_model_stream(request_id, ModelStreamUpdate::Discard);
            }
        };
        let call = self.plugins.dispatch_model_call(plugin_ctx, req, |request| {
            Box::pin(async {
                discard_preview();
                let mut stream = self.llm.stream(request).await?;
                loop {
                    match stream.recv().await {
                        Some(Ok(LlmStreamChunk::Done(response))) => return Ok(response),
                        Some(Ok(LlmStreamChunk::Reset { reason })) => {
                            preview_open.store(false, Ordering::Relaxed);
                            ctx.observe_model_stream(
                                request_id,
                                ModelStreamUpdate::Reset { reason },
                            );
                        }
                        Some(Ok(delta)) => {
                            preview_open.store(true, Ordering::Relaxed);
                            ctx.observe_model_stream(request_id, ModelStreamUpdate::Delta(delta));
                        }
                        Some(Err(err)) => {
                            discard_preview();
                            return Err(err);
                        }
                        None => {
                            discard_preview();
                            return Err(CoreError::Model(
                                "[transient:network] model stream closed before Done".to_owned(),
                            ));
                        }
                    }
                }
            })
        });

        let result = tokio::select! {
            biased;
            _ = ctx.cancelled() => Err(CoreError::Cancelled),
            result = call => result,
        };
        if result.is_err() {
            discard_preview();
        }
        result
    }

    #[allow(clippy::too_many_lines)]
    async fn run_agent_loop(
        &self,
        task: &AgentTask,
        initial_messages: Vec<ChatMessage>,
        ctx: &ExecutionContext,
        plugin_ctx: &PluginContext,
        start_ctx: &mut AgentStartContext,
    ) -> CoreResult<AgentRunOutcome> {
        let executor_kind = ExecutorKind::Native;

        let (blocking_plugin, start_decision) = self
            .plugins
            .dispatch_before_agent(plugin_ctx, start_ctx)
            .await?;

        match start_decision {
            HookDecision::Continue => {}
            HookDecision::Block { reason } => {
                let plugin_id = blocking_plugin.unwrap_or_else(|| "unknown".to_owned());
                ctx.session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        executor_kind.clone(),
                        EventPayload::HookDecision {
                            stage: HookStage::BeforeAgent,
                            plugin_id: plugin_id.clone(),
                            decision: "block".to_owned(),
                            reason: Some(reason.clone()),
                        },
                    ))
                    .await?;
                return Err(CoreError::HookBlocked {
                    stage: HookStage::BeforeAgent,
                    plugin_id,
                    reason,
                });
            }
            HookDecision::Retry { feedback } => {
                let plugin_id = blocking_plugin.unwrap_or_else(|| "unknown".to_owned());
                ctx.session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        executor_kind.clone(),
                        EventPayload::HookDecision {
                            stage: HookStage::BeforeAgent,
                            plugin_id: plugin_id.clone(),
                            decision: "retry".to_owned(),
                            reason: Some(feedback.clone()),
                        },
                    ))
                    .await?;
                return Err(CoreError::HookBlocked {
                    stage: HookStage::BeforeAgent,
                    plugin_id,
                    reason: feedback,
                });
            }
        }

        let frozen_prefix = start_ctx.static_system_prefix.clone();

        ctx.session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                executor_kind.clone(),
                EventPayload::UserInput {
                    content: task.prompt.clone(),
                    metadata: extract_user_input_anchor_metadata(&task.metadata),
                },
            ))
            .await?;

        let mut messages = initial_messages;
        messages.push(ChatMessage::user(task.prompt.clone()));
        let mut total_usage = TokenUsage::default();
        let mut last_response: Option<String> = None;
        let mut stop_retry_count: usize = 0;
        let mut reactive_overflow_attempts: usize = 0;
        let mut consecutive_truncated_tool_steps: usize = 0;
        let mut token_compaction_floor: Option<u64> = None;

        let mut tool_ctx = ToolContext::new(
            ctx.session_id.clone(),
            ctx.agent_id.clone(),
            ctx.workspace_root.clone(),
        )
        .with_work_dir(start_ctx.work_dir.clone());
        tool_ctx.env = start_ctx.env.clone();
        if let Some(sb) = &ctx.sandbox {
            tool_ctx = tool_ctx.with_sandbox(Arc::clone(sb));
        }
        if let Some(handle) = &start_ctx.sandbox_handle {
            tool_ctx = tool_ctx.with_sandbox_handle(handle.clone());
        }
        if let Some(cancel) = &ctx.cancel_rx {
            tool_ctx = tool_ctx.with_cancel(cancel.clone());
        }

        let wrapped_runner = WrappedToolRunner {
            plugins: Arc::clone(&self.plugins),
            plugin_ctx: plugin_ctx.clone(),
            tool_registry: Arc::clone(&self.tool_registry),
        };
        tool_ctx = tool_ctx.with_tool_runner(Arc::new(wrapped_runner.clone()));

        let (verified, termination) = 'outer: loop {
            // Inner autonomous loop
            loop {
                if ctx.is_cancelled() {
                    return Err(CoreError::Cancelled);
                }

                let limits = ctx.session.budget_limits().await;
                let usage = ctx.session.budget_usage().await;
                let budget_reason = if limits.max_steps > 0 && usage.steps >= limits.max_steps {
                    Some(format!("max_steps ({}) exceeded", limits.max_steps))
                } else if limits.max_tokens > 0 && usage.total_tokens >= limits.max_tokens {
                    Some(format!("max_tokens ({}) exceeded", limits.max_tokens))
                } else if limits.max_wall_secs > 0 && usage.elapsed_secs >= limits.max_wall_secs {
                    Some(format!(
                        "max_wall_secs ({}) exceeded",
                        limits.max_wall_secs
                    ))
                } else {
                    None
                };

                if let Some(reason) = budget_reason {
                    break 'outer (false, RunTermination::BudgetExceeded { reason });
                }

                // Drain steering messages before model turn
                let steerings = ctx.session.drain_steering().await?;
                for steer in steerings {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            executor_kind.clone(),
                            EventPayload::SteeringInject {
                                content: steer.content.clone(),
                                source: steer.source,
                            },
                        ))
                        .await?;
                    messages.push(ChatMessage::user(steer.content));
                }

                let tool_specs = self.snapshot_tool_specs()?;
                let trigger = if let Some(threshold) = self.config.compaction_token_threshold {
                    let current_tokens = estimate_input_tokens(
                        &frozen_prefix,
                        &messages,
                        tool_specs.iter().filter(|tool| !tool.deferred),
                    );
                    if current_tokens <= threshold {
                        token_compaction_floor = None;
                    }
                    let effective_threshold = token_compaction_floor.unwrap_or(threshold);
                    if current_tokens > effective_threshold {
                        Some(CompactionTrigger::TokenBudget)
                    } else if self
                        .config
                        .compaction_message_threshold
                        .is_some_and(|msg_threshold| messages.len() > msg_threshold)
                    {
                        Some(CompactionTrigger::MessageCount)
                    } else {
                        None
                    }
                } else if self
                    .config
                    .compaction_message_threshold
                    .is_some_and(|threshold| messages.len() > threshold)
                {
                    Some(CompactionTrigger::MessageCount)
                } else {
                    None
                };
                if let Some(trigger) = trigger {
                    let (ckpt_opt, _) = self
                        .compact_messages_inner(
                            plugin_ctx,
                            ctx.session.as_ref(),
                            &mut messages,
                            trigger,
                            None,
                        )
                        .await?;
                    if trigger == CompactionTrigger::TokenBudget
                        && ckpt_opt.is_some()
                        && let Some(threshold) = self.config.compaction_token_threshold
                    {
                        let post_tokens = estimate_input_tokens(
                            &frozen_prefix,
                            &messages,
                            tool_specs.iter().filter(|tool| !tool.deferred),
                        );
                        if post_tokens > threshold {
                            // Even after stripping unsigned reasoning and tightening the tail, the
                            // remaining indivisible tail still exceeds `threshold`. Require
                            // meaningful context growth before re-attempting TokenBudget compaction
                            // so we never thrash compaction on every step (ReactiveOverflow still
                            // handles hard provider context limits).
                            let backoff = (threshold / 5).max(512);
                            token_compaction_floor = Some(post_tokens.saturating_add(backoff));
                        } else {
                            token_compaction_floor = None;
                        }
                    }
                }

                let pinned = ctx.session.pinned_constraints().await;
                let mut turn_messages = messages.clone();
                let mut visible_tool_mask: Option<BTreeSet<String>> = None;

                let (bm_plugin, bm_decision) = {
                    let mut mctx = ModelHookContext {
                        step: usage.steps,
                        static_system_prefix: &frozen_prefix,
                        messages: &mut turn_messages,
                        tools: &tool_specs,
                        visible_tool_mask: &mut visible_tool_mask,
                        pinned_constraints: &pinned,
                        role: &task.role,
                    };
                    self.plugins
                        .dispatch_before_model(plugin_ctx, &mut mctx)
                        .await?
                };

                match bm_decision {
                    HookDecision::Continue => {
                        for msg in &mut turn_messages {
                            if let Some(source) =
                                msg.unpersisted_plugin_context_source().map(str::to_owned)
                            {
                                msg.mark_plugin_context_persisted();
                                ctx.session
                                    .append_event(EventEnvelope::new(
                                        None,
                                        ctx.agent_id.clone(),
                                        executor_kind.clone(),
                                        EventPayload::SteeringInject {
                                            content: msg.content.clone(),
                                            source,
                                        },
                                    ))
                                    .await?;
                                messages.push(msg.clone());
                            }
                        }
                    }
                    HookDecision::Block { reason } => {
                        let plugin_id = bm_plugin.unwrap_or_else(|| "unknown".to_owned());
                        ctx.session
                            .append_event(EventEnvelope::new(
                                None,
                                ctx.agent_id.clone(),
                                executor_kind.clone(),
                                EventPayload::HookDecision {
                                    stage: HookStage::BeforeModel,
                                    plugin_id: plugin_id.clone(),
                                    decision: "block".to_owned(),
                                    reason: Some(reason.clone()),
                                },
                            ))
                            .await?;
                        return Err(CoreError::HookBlocked {
                            stage: HookStage::BeforeModel,
                            plugin_id,
                            reason,
                        });
                    }
                    HookDecision::Retry { feedback } => {
                        let plugin_id = bm_plugin.unwrap_or_else(|| "unknown".to_owned());
                        ctx.session
                            .append_event(EventEnvelope::new(
                                None,
                                ctx.agent_id.clone(),
                                executor_kind.clone(),
                                EventPayload::HookDecision {
                                    stage: HookStage::BeforeModel,
                                    plugin_id,
                                    decision: "retry".to_owned(),
                                    reason: Some(feedback.clone()),
                                },
                            ))
                            .await?;
                        ctx.session.increment_step().await?;
                        messages.push(ChatMessage::user(feedback));
                        continue;
                    }
                }

                let req = LlmRequest {
                    model: task.model.clone(),
                    static_system_prefix: frozen_prefix.clone(),
                    messages: turn_messages,
                    tools: tool_specs,
                    visible_tool_mask,
                    reasoning_effort: None,
                    cache_hint: None,
                    temperature: None,
                    max_tokens: None,
                    timeout_ms: None,
                };

                let visible_tools = req
                    .effective_tools()
                    .into_iter()
                    .map(|t| t.name.clone())
                    .collect();
                let request_id = ctx
                    .session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        executor_kind.clone(),
                        EventPayload::ModelRequest {
                            model: req.model.clone(),
                            static_prefix_hash: req.prefix_hash(),
                            message_count: req.messages.len(),
                            visible_tools,
                            reasoning_effort: req.reasoning_effort,
                        },
                    ))
                    .await?;

                let mut resp = match self
                    .stream_model_call(ctx, plugin_ctx, &request_id, req)
                    .await
                {
                    Ok(resp) => {
                        reactive_overflow_attempts = 0;
                        resp
                    }
                    Err(err)
                        if is_prompt_too_long_error(&err) && reactive_overflow_attempts < 2 =>
                    {
                        ctx.observe_model_stream(&request_id, ModelStreamUpdate::Discard);
                        reactive_overflow_attempts += 1;
                        // Anchor attempt 1 to the actual active message count so large profile
                        // `compaction_keep_recent` values (e.g. 20) still shrink short-but-dense
                        // sessions; if attempt 1 cannot split, immediately fall through to `2`.
                        let mut keep_override = if reactive_overflow_attempts == 1 {
                            self.config
                                .compaction_keep_recent
                                .min(messages.len())
                                .saturating_div(2)
                                .max(2)
                        } else {
                            2
                        };
                        let (mut ckpt_opt, _) = self
                            .compact_messages_inner(
                                plugin_ctx,
                                ctx.session.as_ref(),
                                &mut messages,
                                CompactionTrigger::ReactiveOverflow {
                                    keep_recent_override: keep_override,
                                },
                                None,
                            )
                            .await?;
                        if ckpt_opt.is_none() && keep_override > 2 {
                            keep_override = 2;
                            let (fallback_ckpt, _) = self
                                .compact_messages_inner(
                                    plugin_ctx,
                                    ctx.session.as_ref(),
                                    &mut messages,
                                    CompactionTrigger::ReactiveOverflow {
                                        keep_recent_override: keep_override,
                                    },
                                    None,
                                )
                                .await?;
                            ckpt_opt = fallback_ckpt;
                        }
                        if ckpt_opt.is_some() {
                            tracing::warn!(
                                attempt = reactive_overflow_attempts,
                                keep_recent = keep_override,
                                remaining_messages = messages.len(),
                                error = %err,
                                "reactive overflow compaction succeeded; transparently retrying model request"
                            );
                            continue;
                        }
                        return Err(err);
                    }
                    Err(err) => return Err(err),
                };

                ctx.session.increment_step().await?;
                ctx.session.record_usage(&resp.usage).await?;
                total_usage.accumulate(&resp.usage);

                let validation = self.plugins.dispatch_after_model(plugin_ctx, &mut resp);
                let validation = tokio::select! {
                    biased;
                    _ = ctx.cancelled() => Err(CoreError::Cancelled),
                    result = validation => result,
                };
                if !matches!(&validation, Ok((_, HookDecision::Continue))) {
                    ctx.observe_model_stream(&request_id, ModelStreamUpdate::Discard);
                }
                let (am_plugin, am_decision) = validation?;

                match am_decision {
                    HookDecision::Continue => {}
                    HookDecision::Block { reason } => {
                        let plugin_id = am_plugin.unwrap_or_else(|| "unknown".to_owned());
                        ctx.session
                            .append_event(EventEnvelope::new(
                                None,
                                ctx.agent_id.clone(),
                                executor_kind.clone(),
                                EventPayload::HookDecision {
                                    stage: HookStage::AfterModel,
                                    plugin_id: plugin_id.clone(),
                                    decision: "block".to_owned(),
                                    reason: Some(reason.clone()),
                                },
                            ))
                            .await?;
                        return Err(CoreError::HookBlocked {
                            stage: HookStage::AfterModel,
                            plugin_id,
                            reason,
                        });
                    }
                    HookDecision::Retry { feedback } => {
                        let plugin_id = am_plugin.unwrap_or_else(|| "unknown".to_owned());
                        ctx.session
                            .append_event(EventEnvelope::new(
                                None,
                                ctx.agent_id.clone(),
                                executor_kind.clone(),
                                EventPayload::HookDecision {
                                    stage: HookStage::AfterModel,
                                    plugin_id,
                                    decision: "retry".to_owned(),
                                    reason: Some(feedback.clone()),
                                },
                            ))
                            .await?;
                        messages.push(ChatMessage {
                            role: Role::Assistant,
                            content: resp.content.clone(),
                            tool_call_id: None,
                            tool_name: None,
                            tool_calls: resp.tool_calls.clone(),
                            reasoning_content: resp.reasoning_content.clone(),
                            opaque_state: resp.opaque_state.clone(),
                        });
                        for call in &resp.tool_calls {
                            ctx.session
                                .append_event(EventEnvelope::new(
                                    None,
                                    ctx.agent_id.clone(),
                                    executor_kind.clone(),
                                    EventPayload::ToolCall {
                                        call_id: call.call_id.clone(),
                                        tool_name: call.name.clone(),
                                        arguments: call.arguments.clone(),
                                    },
                                ))
                                .await?;
                            let reject_output = ToolOutput::err("Rejected by after_model hook")
                                .with_metadata("after_model_rejected", serde_json::Value::Bool(true));
                            ctx.session
                                .append_event(EventEnvelope::new(
                                    None,
                                    ctx.agent_id.clone(),
                                    executor_kind.clone(),
                                    EventPayload::ToolResult {
                                        call_id: call.call_id.clone(),
                                        tool_name: call.name.clone(),
                                        output: reject_output.clone(),
                                        duration_ms: 0,
                                    },
                                ))
                                .await?;
                            messages.push(ChatMessage::tool_result(
                                call.call_id.clone(),
                                call.name.clone(),
                                reject_output.content,
                            ));
                        }
                        messages.push(ChatMessage::user(feedback));
                        continue;
                    }
                }

                if ctx.is_cancelled() {
                    ctx.observe_model_stream(&request_id, ModelStreamUpdate::Discard);
                    return Err(CoreError::Cancelled);
                }

                let truncated_tool_turn =
                    !resp.tool_calls.is_empty() && resp.finish_reason == FinishReason::Length;
                let imitated_truncated_tool_turn = !resp.tool_calls.is_empty()
                    && !truncated_tool_turn
                    && has_truncated_sentinel_call(&resp.tool_calls);
                let truncation_tool_feedback = if truncated_tool_turn {
                    let msg = {
                        let t = resp.content.trim_start();
                        if t.starts_with(OUTPUT_CEILING_TRUNCATED_PREFIX)
                            || t.starts_with(MALFORMED_TOOL_ARGS_PREFIX)
                            || t.starts_with(SALVAGE_CAPPED_PREFIX)
                        {
                            resp.content.trim().to_owned()
                        } else {
                            "Model output limit reached before tool arguments completed. Do not resend the same payload; split the work into smaller tool calls and retry.".to_owned()
                        }
                    };
                    sanitize_assistant_truncation_contamination(
                        &mut resp.content,
                        &mut resp.tool_calls,
                    );
                    Some(msg)
                } else if imitated_truncated_tool_turn {
                    sanitize_assistant_truncation_contamination(
                        &mut resp.content,
                        &mut resp.tool_calls,
                    );
                    Some(
                        "Rejected placeholder tool call: do NOT emit '__qioqio_output_truncated' \
                         or repeat '[output_ceiling:truncated]' text. Call the tool with real, \
                         complete arguments or reply directly to the user."
                            .to_owned(),
                    )
                } else {
                    None
                };

                ctx.session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        executor_kind.clone(),
                        EventPayload::ModelResponse {
                            model: resp.model.clone(),
                            content: resp.content.clone(),
                            reasoning_content: resp.reasoning_content.clone(),
                            tool_calls: resp.tool_calls.clone(),
                            usage: resp.usage,
                            finish_reason: resp.finish_reason.clone(),
                            opaque_state: resp.opaque_state.clone(),
                        },
                    ))
                    .await?;

                last_response = Some(resp.content.clone());
                messages.push(ChatMessage {
                    role: Role::Assistant,
                    content: resp.content.clone(),
                    tool_call_id: None,
                    tool_name: None,
                    tool_calls: resp.tool_calls.clone(),
                    reasoning_content: resp.reasoning_content.clone(),
                    opaque_state: resp.opaque_state.clone(),
                });

                if resp.tool_calls.is_empty() {
                    break;
                }

                let waves = self.partition_tool_waves(resp.tool_calls)?;
                let mut steered = false;
                let mut deferred_steering: Vec<SteeringMessage> = Vec::new();

                for wave_idx in 0..waves.len() {
                    let pending_steering = ctx.session.drain_steering().await?;
                    if !pending_steering.is_empty() {
                        if pending_steering.iter().any(|s| s.preempt) {
                            for skipped_wave in &waves[wave_idx..] {
                                for call in skipped_wave {
                                    ctx.session
                                        .append_event(EventEnvelope::new(
                                            None,
                                            ctx.agent_id.clone(),
                                            executor_kind.clone(),
                                            EventPayload::ToolCall {
                                                call_id: call.call_id.clone(),
                                                tool_name: call.name.clone(),
                                                arguments: call.arguments.clone(),
                                            },
                                        ))
                                        .await?;
                                    let skip_output =
                                        ToolOutput::ok("Skipped due to steering injection");
                                    ctx.session
                                        .append_event(EventEnvelope::new(
                                            None,
                                            ctx.agent_id.clone(),
                                            executor_kind.clone(),
                                            EventPayload::ToolResult {
                                                call_id: call.call_id.clone(),
                                                tool_name: call.name.clone(),
                                                output: skip_output.clone(),
                                                duration_ms: 0,
                                            },
                                        ))
                                        .await?;
                                    messages.push(ChatMessage::tool_result(
                                        call.call_id.clone(),
                                        call.name.clone(),
                                        skip_output.content,
                                    ));
                                }
                            }

                            for steer in deferred_steering.drain(..).chain(pending_steering) {
                                ctx.session
                                    .append_event(EventEnvelope::new(
                                        None,
                                        ctx.agent_id.clone(),
                                        executor_kind.clone(),
                                        EventPayload::SteeringInject {
                                            content: steer.content.clone(),
                                            source: steer.source,
                                        },
                                    ))
                                    .await?;
                                messages.push(ChatMessage::user(steer.content));
                            }

                            steered = true;
                            break;
                        }
                        deferred_steering.extend(pending_steering);
                    }

                    let wave = waves[wave_idx].clone();
                    for call in &wave {
                        ctx.session
                            .append_event(EventEnvelope::new(
                                None,
                                ctx.agent_id.clone(),
                                executor_kind.clone(),
                                EventPayload::ToolCall {
                                    call_id: call.call_id.clone(),
                                    tool_name: call.name.clone(),
                                    arguments: call.arguments.clone(),
                                },
                            ))
                            .await?;
                    }

                    let results = if let Some(ref feedback) = truncation_tool_feedback {
                        wave.into_iter()
                            .map(|call| ToolResult {
                                call_id: call.call_id,
                                tool_name: call.name,
                                output: ToolOutput::err(feedback.clone()),
                                duration_ms: 0,
                            })
                            .collect()
                    } else {
                        self.tool_dispatcher
                            .dispatch_batch(wave, &tool_ctx, &wrapped_runner)
                            .await?
                    };

                    for res in results {
                        messages.push(ChatMessage::tool_result(
                            res.call_id.clone(),
                            res.tool_name.clone(),
                            res.output.content.clone(),
                        ));
                        ctx.session
                            .append_event(EventEnvelope::new(
                                None,
                                ctx.agent_id.clone(),
                                executor_kind.clone(),
                                EventPayload::ToolResult {
                                    call_id: res.call_id,
                                    tool_name: res.tool_name,
                                    output: res.output,
                                    duration_ms: res.duration_ms,
                                },
                            ))
                            .await?;
                    }
                }

                if truncation_tool_feedback.is_some() {
                    consecutive_truncated_tool_steps += 1;
                    if consecutive_truncated_tool_steps >= MAX_CONSECUTIVE_TRUNCATED_TOOL_STEPS {
                        let reason = if imitated_truncated_tool_turn {
                            "model repeatedly emitted synthetic '__qioqio_output_truncated' placeholder tool calls instead of real arguments"
                        } else {
                            "model hit the per-response output limit on consecutive tool calls"
                        };
                        return Err(CoreError::Model(format!(
                            "[permanent:output_ceiling] aborting turn after \
                             {consecutive_truncated_tool_steps} consecutive truncated tool steps: {reason}"
                        )));
                    }
                } else {
                    consecutive_truncated_tool_steps = 0;
                }

                if !steered && !deferred_steering.is_empty() {
                    for steer in deferred_steering {
                        ctx.session
                            .append_event(EventEnvelope::new(
                                None,
                                ctx.agent_id.clone(),
                                executor_kind.clone(),
                                EventPayload::SteeringInject {
                                    content: steer.content.clone(),
                                    source: steer.source,
                                },
                            ))
                            .await?;
                        messages.push(ChatMessage::user(steer.content));
                    }
                }

                if steered {
                    continue;
                }
            }

            // Outer loop: drain any steering messages that arrived while the model was
            // generating a text-only response so mid-flight user steers are never silently dropped.
            let late_steerings = ctx.session.drain_steering().await?;
            if !late_steerings.is_empty() {
                for steer in late_steerings {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            executor_kind.clone(),
                            EventPayload::SteeringInject {
                                content: steer.content.clone(),
                                source: steer.source,
                            },
                        ))
                        .await?;
                    messages.push(ChatMessage::user(steer.content));
                }
                continue;
            }

            // Outer loop: check follow-ups before on_stop verification
            if let Some(followup) = ctx.session.pop_followup().await? {
                ctx.session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        executor_kind.clone(),
                        EventPayload::UserInput {
                            content: followup.prompt.clone(),
                            metadata: followup.metadata,
                        },
                    ))
                    .await?;
                messages.push(ChatMessage::user(followup.prompt));
                continue;
            }

            // Stop verification
            let stop_ctx = StopContext {
                stop_retry_count,
                max_stop_retries: self.plugins.max_stop_retries(),
                last_response: last_response.clone(),
                last_head_event_id: ctx.session.head_event().await?,
                work_dir: start_ctx.work_dir.clone(),
                diagnostics: Vec::new(),
            };

            match self.plugins.dispatch_on_stop(plugin_ctx, &stop_ctx).await? {
                StopVerdict::Allow => {
                    break (true, RunTermination::Completed);
                }
                StopVerdict::Retry {
                    plugin_id,
                    feedback,
                } => {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            executor_kind.clone(),
                            EventPayload::HookDecision {
                                stage: HookStage::OnStop,
                                plugin_id,
                                decision: "retry".to_owned(),
                                reason: Some(feedback.clone()),
                            },
                        ))
                        .await?;
                    stop_retry_count = stop_retry_count.saturating_add(1);
                    messages.push(ChatMessage::user(feedback));
                    continue;
                }
                StopVerdict::RetryLimitExceeded {
                    plugin_id,
                    retries,
                    last_feedback,
                } => {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            executor_kind.clone(),
                            EventPayload::HookDecision {
                                stage: HookStage::OnStop,
                                plugin_id,
                                decision: "retry_limit_exceeded".to_owned(),
                                reason: Some(last_feedback.clone()),
                            },
                        ))
                        .await?;
                    break (
                        false,
                        RunTermination::MaxStopRetriesExceeded {
                            retries,
                            last_feedback,
                        },
                    );
                }
                StopVerdict::Block { plugin_id, reason } => {
                    ctx.session
                        .append_event(EventEnvelope::new(
                            None,
                            ctx.agent_id.clone(),
                            executor_kind.clone(),
                            EventPayload::HookDecision {
                                stage: HookStage::OnStop,
                                plugin_id: plugin_id.clone(),
                                decision: "block".to_owned(),
                                reason: Some(reason.clone()),
                            },
                        ))
                        .await?;
                    return Err(CoreError::HookBlocked {
                        stage: HookStage::OnStop,
                        plugin_id,
                        reason,
                    });
                }
            }
        };

        let final_usage = ctx.session.budget_usage().await;
        let head_event_id = ctx.session.head_event().await?;
        Ok(AgentRunOutcome {
            task_id: task.task_id.clone(),
            agent_id: ctx.agent_id.clone(),
            executor_kind,
            final_output: last_response.unwrap_or_default(),
            steps: final_usage.steps,
            usage: total_usage,
            head_event_id,
            verified,
            termination,
        })
    }
}

#[cfg(test)]
mod tests;
