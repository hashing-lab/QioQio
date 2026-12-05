use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;

use crate::error::{CoreError, CoreResult};
use crate::event::{EventEnvelope, EventPayload};
use crate::executor::{AgentRunOutcome, AgentTask, ExecutionContext, RunTermination};
use crate::model::{
    ChatMessage, FinishReason, LlmProvider, LlmRequest, LlmResponse, LlmStreamChunk,
    ModelStreamUpdate, Role, ToolCallSpec, ToolSpec,
};
use crate::plugin::{
    AgentStartContext, CompactContext, HookDecision, ModelHookContext, PluginContext,
    PluginManager, StopContext, StopVerdict,
};
use crate::session::{SessionState, SessionStatus};
use crate::tool::{
    DefaultToolDispatcher, ToolContext, ToolDispatcher, ToolOutput, ToolRegistry, ToolResult,
    ToolRunner,
};
use crate::types::{EventId, ExecutorKind, HookStage, TokenUsage, ToolCallId, fnv1a_hex};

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

fn message_token_units(messages: &[ChatMessage]) -> u64 {
    messages
        .iter()
        .map(|message| {
            let mut units = 4 + text_token_units(&message.content);
            for text in [
                message.reasoning_content.as_deref(),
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
        })
        .sum()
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
        self.compact_messages_inner(
            plugin_ctx,
            session,
            messages,
            CompactionTrigger::Manual,
        )
        .await
    }

    async fn compact_messages_inner(
        &self,
        plugin_ctx: &PluginContext,
        session: &dyn SessionState,
        messages: &mut Vec<ChatMessage>,
        trigger: CompactionTrigger,
    ) -> CoreResult<()> {
        let keep_recent = match trigger {
            CompactionTrigger::TokenBudget => self.config.compaction_keep_recent.max(1),
            _ => self.config.compaction_keep_recent,
        }
        .min(messages.len());
        let mut split_at = messages.len().saturating_sub(keep_recent);
        while split_at > 0 && messages.get(split_at).is_some_and(|m| m.role == Role::Tool) {
            split_at -= 1;
        }
        if split_at == 0
            || (trigger == CompactionTrigger::TokenBudget
                && messages[..split_at].iter().all(|m| m.role == Role::System))
        {
            return Ok(());
        }

        let pinned_constraints = session.pinned_constraints().await;
        let retained_len = messages.len().saturating_sub(split_at);
        let min_projected_len =
            usize::from(!pinned_constraints.is_empty()) + 1 + retained_len;
        if trigger == CompactionTrigger::MessageCount && min_projected_len >= messages.len() {
            return Ok(());
        }

        let head_id = session.head_event().await?;
        let mut compact_ctx = CompactContext {
            pinned_constraints,
            messages: messages.clone(),
            target_token_budget: self.config.compaction_target_tokens,
            compacted_summary: None,
            pruned_up_to: head_id,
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
            return Ok(());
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
        projected.push(ChatMessage::system(format!("Compaction summary:\n{summary}")));
        if trigger == CompactionTrigger::TokenBudget
            && message_token_units(&projected) >= message_token_units(&messages[..split_at])
        {
            return Ok(());
        }

        let pinned_hash = fnv1a_hex(compact_ctx.pinned_constraints.join("\n").as_bytes());
        let pruned_up_to = compact_ctx
            .pruned_up_to
            .unwrap_or_else(|| EventId::from_string("root"));
        let kept_messages = messages[split_at..].to_vec();

        session
            .append_event(EventEnvelope::new(
                None,
                plugin_ctx.agent_id.clone(),
                plugin_ctx.executor_kind.clone(),
                EventPayload::CompactionCheckpoint {
                    summary: summary.clone(),
                    pruned_up_to,
                    pinned_constraints_hash: pinned_hash,
                    kept_messages,
                },
            ))
            .await?;

        projected.extend(messages.split_off(split_at));
        *messages = projected;
        Ok(())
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
        match self.run_inner(task, ctx).await {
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
            .run_agent_loop(&task, ctx, &plugin_ctx, &mut start_ctx)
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
                    metadata: BTreeMap::new(),
                },
            ))
            .await?;

        let mut messages = vec![ChatMessage::user(task.prompt.clone())];
        let mut total_usage = TokenUsage::default();
        let mut last_response: Option<String> = None;
        let mut stop_retry_count: usize = 0;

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
                let trigger = if self.config.compaction_token_threshold.is_some_and(|threshold| {
                    estimate_input_tokens(
                        &frozen_prefix,
                        &messages,
                        tool_specs.iter().filter(|tool| !tool.deferred),
                    ) > threshold
                }) {
                    Some(CompactionTrigger::TokenBudget)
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
                    self.compact_messages_inner(
                        plugin_ctx,
                        ctx.session.as_ref(),
                        &mut messages,
                        trigger,
                    )
                    .await?;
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
                    HookDecision::Continue => {}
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

                let mut resp = self.stream_model_call(ctx, plugin_ctx, &request_id, req).await?;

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
                ctx.session
                    .append_event(EventEnvelope::new(
                        None,
                        ctx.agent_id.clone(),
                        executor_kind.clone(),
                        EventPayload::ModelResponse {
                            model: resp.model.clone(),
                            content: resp.content.clone(),
                            tool_calls: resp.tool_calls.clone(),
                            usage: resp.usage,
                            finish_reason: resp.finish_reason.clone(),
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

                let truncated = resp.finish_reason == FinishReason::Length;
                let waves = self.partition_tool_waves(resp.tool_calls)?;
                let mut steered = false;

                for wave_idx in 0..waves.len() {
                    let pending_steering = ctx.session.drain_steering().await?;
                    if !pending_steering.is_empty() {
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

                        for steer in pending_steering {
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

                    let results = if truncated {
                        wave.into_iter()
                            .map(|call| ToolResult {
                                call_id: call.call_id,
                                tool_name: call.name,
                                output: ToolOutput::err(
                                    "Model output limit reached before tool arguments completed",
                                ),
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

                if steered {
                    continue;
                }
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
mod tests {
    use super::*;
    use crate::blackboard::InMemoryBlackboardStore;
    use crate::event::{EventLog, InMemoryEventLog};
    use crate::model::{FinishReason, LlmResponse};
    use crate::plugin::{HarnessPlugin, ModelCallNext, PluginContext, ToolCallNext};
    use crate::session::{DefaultSessionState, FollowUpTask, SteeringMessage};
    use crate::tool::Tool;
    use crate::types::{AgentId, BudgetLimits, Durability, PluginMetadata, SessionId, TaskId};
    use serde_json::{Value, json};
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::Mutex;

    struct ScriptedMockLlm {
        responses: Mutex<VecDeque<LlmResponse>>,
        recorded_requests: Mutex<Vec<LlmRequest>>,
    }

    impl ScriptedMockLlm {
        fn new(responses: Vec<LlmResponse>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                recorded_requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.recorded_requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for ScriptedMockLlm {
        fn provider_id(&self) -> &str {
            "scripted-mock"
        }

        async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
            self.recorded_requests.lock().unwrap().push(request);
            let mut guard = self.responses.lock().unwrap();
            if let Some(resp) = guard.pop_front() {
                Ok(resp)
            } else {
                Ok(LlmResponse {
                    model: "mock".to_owned(),
                    content: "done".to_owned(),
                    reasoning_content: None,
                    tool_calls: vec![],
                    usage: TokenUsage {
                        input_tokens: 5,
                        output_tokens: 5,
                        ..Default::default()
                    },
                    finish_reason: FinishReason::Stop,
                    opaque_state: None,
                })
            }
        }
    }

    fn text_resp(text: &str) -> LlmResponse {
        LlmResponse {
            model: "mock".to_owned(),
            content: text.to_owned(),
            reasoning_content: None,
            tool_calls: vec![],
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            },
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        }
    }

    fn tool_resp(calls: Vec<ToolCallSpec>) -> LlmResponse {
        LlmResponse {
            model: "mock".to_owned(),
            content: String::new(),
            reasoning_content: None,
            tool_calls: calls,
            usage: TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            },
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        }
    }

    fn make_ctx(session: Arc<dyn SessionState>) -> ExecutionContext {
        ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("agent-1"),
            workspace_root: PathBuf::from("."),
            work_dir: PathBuf::from("."),
            event_log: session.event_log(),
            session,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        }
    }

    fn make_task(prompt: &str, budget: BudgetLimits) -> AgentTask {
        AgentTask {
            task_id: TaskId::new(),
            prompt: prompt.to_owned(),
            role: "developer".to_owned(),
            static_system_prefix: "FROZEN_PREFIX".to_owned(),
            model: "mock".to_owned(),
            budget,
            metadata: BTreeMap::new(),
        }
    }

    struct MaskTogglingPlugin {
        meta: PluginMetadata,
    }

    #[async_trait]
    impl HarnessPlugin for MaskTogglingPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn before_model(
            &self,
            _ctx: &PluginContext,
            model_ctx: &mut ModelHookContext<'_>,
        ) -> CoreResult<HookDecision> {
            model_ctx
                .messages
                .insert(0, ChatMessage::system(format!("bb-turn-{}", model_ctx.step)));
            if model_ctx.step.is_multiple_of(2) {
                *model_ctx.visible_tool_mask =
                    Some(["t_alpha".to_owned()].into_iter().collect());
            } else {
                *model_ctx.visible_tool_mask =
                    Some(["t_beta".to_owned()].into_iter().collect());
            }
            Ok(HookDecision::Continue)
        }
    }

    struct SimpleTool {
        name: String,
        safe: bool,
    }

    #[async_trait]
    impl Tool for SimpleTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(&self.name, "simple", BTreeMap::new())
        }

        fn is_concurrency_safe(&self) -> bool {
            self.safe
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            Ok(ToolOutput::ok(format!("ran:{}", self.name)))
        }
    }

    #[tokio::test]
    async fn before_model_projects_context_without_mutating_prefix_or_event_log() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SimpleTool {
            name: "t_alpha".to_owned(),
            safe: true,
        }))
        .unwrap();
        reg.register_builtin(Arc::new(SimpleTool {
            name: "t_beta".to_owned(),
            safe: true,
        }))
        .unwrap();

        let plugins = Arc::new(PluginManager::new(3));
        plugins
            .mount(
                Arc::new(MaskTogglingPlugin {
                    meta: PluginMetadata {
                        id: "projector".to_owned(),
                        name: "projector".to_owned(),
                        version: "0.1.0".to_owned(),
                        durability: Durability::Substrate,
                        description: "projects".to_owned(),
                    },
                }),
                &mut reg,
            )
            .unwrap();

        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "t_alpha",
                json!({}),
            )]),
            tool_resp(vec![ToolCallSpec::new(
                ToolCallId::from_string("c2"),
                "t_beta",
                json!({}),
            )]),
            text_resp("finished"),
        ]));

        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            plugins,
            Arc::new(RwLock::new(reg)),
        );
        let outcome = engine
            .run(make_task("go", BudgetLimits::default()), &make_ctx(session))
            .await
            .unwrap();
        assert!(outcome.verified);
        assert_eq!(outcome.steps, 3);

        let reqs = llm.requests();
        assert_eq!(reqs.len(), 3);
        let base_hash = reqs[0].prefix_hash();
        for req in &reqs {
            assert_eq!(req.static_system_prefix, "FROZEN_PREFIX");
            assert_eq!(req.prefix_hash(), base_hash);
            let names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
            assert_eq!(names, vec!["t_alpha", "t_beta"]);
        }

        let events = log.all_events().await.unwrap();
        let req_hashes: Vec<String> = events
            .iter()
            .filter_map(|e| match &e.payload {
                EventPayload::ModelRequest {
                    static_prefix_hash, ..
                } => Some(static_prefix_hash.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(req_hashes, vec![base_hash.clone(), base_hash.clone(), base_hash]);
        // Injected bb-turn-* system messages must NOT alter prior UserInput event
        assert!(matches!(
            &events[0].payload,
            EventPayload::UserInput { content, .. } if content == "go"
        ));
    }

    struct FailingStopPlugin {
        meta: PluginMetadata,
        block: bool,
    }

    #[async_trait]
    impl HarnessPlugin for FailingStopPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn on_stop(
            &self,
            _ctx: &PluginContext,
            _stop_ctx: &StopContext,
        ) -> CoreResult<HookDecision> {
            if self.block {
                Ok(HookDecision::Block {
                    reason: "hard block".to_owned(),
                })
            } else {
                Ok(HookDecision::Retry {
                    feedback: "tests failing".to_owned(),
                })
            }
        }
    }

    #[tokio::test]
    async fn on_stop_max_stop_retries_prevents_infinite_loop() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        let plugins = Arc::new(PluginManager::new(2));
        plugins
            .mount(
                Arc::new(FailingStopPlugin {
                    meta: PluginMetadata {
                        id: "m07".to_owned(),
                        name: "verifier".to_owned(),
                        version: "0.1.0".to_owned(),
                        durability: Durability::Substrate,
                        description: "always fails".to_owned(),
                    },
                    block: false,
                }),
                &mut reg,
            )
            .unwrap();

        let llm = Arc::new(ScriptedMockLlm::new(vec![
            text_resp("attempt 1"),
            text_resp("attempt 2"),
            text_resp("attempt 3"),
        ]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            plugins,
            Arc::new(RwLock::new(reg)),
        );
        let outcome = engine
            .run(
                make_task("fix bug", BudgetLimits::default()),
                &make_ctx(session.clone()),
            )
            .await
            .unwrap();

        assert_eq!(outcome.steps, 3);
        assert!(!outcome.verified);
        assert_eq!(
            outcome.termination,
            RunTermination::MaxStopRetriesExceeded {
                retries: 2,
                last_feedback: "tests failing".to_owned(),
            }
        );
        assert_eq!(session.status().await, SessionStatus::Failed);
        assert_eq!(llm.requests().len(), 3);
    }

    #[tokio::test]
    async fn on_stop_block_aborts_immediately_without_retries() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        let plugins = Arc::new(PluginManager::new(5));
        plugins
            .mount(
                Arc::new(FailingStopPlugin {
                    meta: PluginMetadata {
                        id: "m07".to_owned(),
                        name: "verifier".to_owned(),
                        version: "0.1.0".to_owned(),
                        durability: Durability::Substrate,
                        description: "blocks".to_owned(),
                    },
                    block: true,
                }),
                &mut reg,
            )
            .unwrap();

        let llm = Arc::new(ScriptedMockLlm::new(vec![text_resp("attempt 1")]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            plugins,
            Arc::new(RwLock::new(reg)),
        );
        let err = engine
            .run(
                make_task("fix bug", BudgetLimits::default()),
                &make_ctx(session.clone()),
            )
            .await
            .unwrap_err();

        assert!(matches!(
            err,
            CoreError::HookBlocked {
                stage: HookStage::OnStop,
                ..
            }
        ));
        assert_eq!(llm.requests().len(), 1);
        assert_eq!(session.status().await, SessionStatus::Failed);
    }

    struct SteeringPushingTool {
        name: String,
        session: Arc<dyn SessionState>,
    }

    #[async_trait]
    impl Tool for SteeringPushingTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(&self.name, "pushes steering", BTreeMap::new())
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            self.session
                .push_steering(SteeringMessage::new("change plan", "user"))
                .await?;
            Ok(ToolOutput::ok("w1-ran"))
        }
    }

    #[tokio::test]
    async fn steering_between_tool_calls_skips_remaining_tools_with_valid_pairing() {
        let log = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));

        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SteeringPushingTool {
            name: "w1".to_owned(),
            session: Arc::clone(&session),
        }))
        .unwrap();
        reg.register_builtin(Arc::new(SimpleTool {
            name: "w2".to_owned(),
            safe: false,
        }))
        .unwrap();

        let c1 = ToolCallId::from_string("call-w1");
        let c2 = ToolCallId::from_string("call-w2");

        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![
                ToolCallSpec::new(c1.clone(), "w1", json!({})),
                ToolCallSpec::new(c2.clone(), "w2", json!({})),
            ]),
            text_resp("acknowledged steering"),
        ]));

        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            Arc::new(PluginManager::new(2)),
            Arc::new(RwLock::new(reg)),
        );
        let outcome = engine
            .run(
                make_task("start", BudgetLimits::default()),
                &make_ctx(session),
            )
            .await
            .unwrap();
        assert!(outcome.verified);

        let events = log.all_events().await.unwrap();
        let has_skipped_w2 = events.iter().any(|e| match &e.payload {
            EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                ..
            } => {
                call_id == &c2
                    && tool_name == "w2"
                    && output.content == "Skipped due to steering injection"
            }
            _ => false,
        });
        assert!(has_skipped_w2);

        let has_steering = events.iter().any(|e| match &e.payload {
            EventPayload::SteeringInject { content, .. } => content == "change plan",
            _ => false,
        });
        assert!(has_steering);

        let reqs = llm.requests();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[1]
            .messages
            .iter()
            .any(|m| m.role == Role::Tool && m.tool_call_id.as_ref() == Some(&c2)));
        assert!(reqs[1]
            .messages
            .iter()
            .any(|m| m.role == Role::User && m.content == "change plan"));
    }

    struct FollowupPushingTool {
        session: Arc<dyn SessionState>,
    }

    #[async_trait]
    impl Tool for FollowupPushingTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("queue_followup", "queues followup", BTreeMap::new())
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            self.session
                .enqueue_followup(FollowUpTask::new("followup task"))
                .await?;
            Ok(ToolOutput::ok("queued"))
        }
    }

    struct StopCounterPlugin {
        meta: PluginMetadata,
        calls: Arc<Mutex<usize>>,
    }

    #[async_trait]
    impl HarnessPlugin for StopCounterPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn on_stop(
            &self,
            _ctx: &PluginContext,
            _stop_ctx: &StopContext,
        ) -> CoreResult<HookDecision> {
            *self.calls.lock().unwrap() += 1;
            Ok(HookDecision::Continue)
        }
    }

    #[tokio::test]
    async fn outer_loop_executes_followup_queue_before_on_stop() {
        let log = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));

        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(FollowupPushingTool {
            session: Arc::clone(&session),
        }))
        .unwrap();

        let stop_calls = Arc::new(Mutex::new(0usize));
        let plugins = Arc::new(PluginManager::new(2));
        plugins
            .mount(
                Arc::new(StopCounterPlugin {
                    meta: PluginMetadata {
                        id: "stop-counter".to_owned(),
                        name: "stop-counter".to_owned(),
                        version: "0.1.0".to_owned(),
                        durability: Durability::Substrate,
                        description: "counts stop calls".to_owned(),
                    },
                    calls: Arc::clone(&stop_calls),
                }),
                &mut reg,
            )
            .unwrap();

        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "queue_followup",
                json!({}),
            )]),
            text_resp("inner 1 done"),
            text_resp("followup done"),
        ]));

        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            plugins,
            Arc::new(RwLock::new(reg)),
        );
        let outcome = engine
            .run(
                make_task("initial", BudgetLimits::default()),
                &make_ctx(session),
            )
            .await
            .unwrap();
        assert!(outcome.verified);
        assert_eq!(outcome.steps, 3);
        assert_eq!(outcome.final_output, "followup done");
        assert_eq!(*stop_calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn budget_limits_halt_runaway_tool_loop() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));

        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SimpleTool {
            name: "spin".to_owned(),
            safe: true,
        }))
        .unwrap();

        let loop_call = ToolCallSpec::new(ToolCallId::from_string("c"), "spin", json!({}));
        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![loop_call.clone()]),
            tool_resp(vec![loop_call.clone()]),
            tool_resp(vec![loop_call]),
        ]));

        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            Arc::new(PluginManager::new(2)),
            Arc::new(RwLock::new(reg)),
        );
        let outcome = engine
            .run(
                make_task(
                    "loop",
                    BudgetLimits {
                        max_steps: 2,
                        max_tokens: 500_000,
                        max_wall_secs: 600,
                    },
                ),
                &make_ctx(session),
            )
            .await
            .unwrap();

        assert!(!outcome.verified);
        assert_eq!(outcome.steps, 2);
        assert!(matches!(
            outcome.termination,
            RunTermination::BudgetExceeded { .. }
        ));
    }

    #[tokio::test]
    async fn compact_messages_emits_checkpoint_and_preserves_pinned_constraints() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            vec!["NEVER_READ_DOT_ENV".to_owned()],
        ));
        let e1 = session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("agent-1"),
                ExecutorKind::Native,
                EventPayload::UserInput {
                    content: "u1".to_owned(),
                    metadata: BTreeMap::new(),
                },
            ))
            .await
            .unwrap();

        let reg = ToolRegistry::new();
        let plugins = Arc::new(PluginManager::new(2));
        let llm = Arc::new(ScriptedMockLlm::new(vec![]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            plugins,
            Arc::new(RwLock::new(reg)),
        )
        .with_config(EngineConfig {
            compaction_message_threshold: Some(2),
            compaction_keep_recent: 1,
            compaction_target_tokens: 500,
            ..Default::default()
        });

        let plugin_ctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("agent-1"),
            executor_kind: ExecutorKind::Native,
            workspace_root: PathBuf::from("."),
            work_dir: PathBuf::from("."),
            session: session.clone(),
            event_log: log.clone(),
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };

        let mut msgs = vec![
            ChatMessage::user("m1"),
            ChatMessage::assistant("m2"),
            ChatMessage::user("m3"),
        ];
        engine
            .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs)
            .await
            .unwrap();

        assert_eq!(msgs.len(), 3);
        assert!(msgs[0].content.contains("NEVER_READ_DOT_ENV"));
        assert!(msgs[1].content.contains("Compacted 2 earlier messages."));
        assert_eq!(msgs[2].content, "m3");

        let events = log.all_events().await.unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[1].payload,
            EventPayload::CompactionCheckpoint { pruned_up_to, .. } if pruned_up_to == &e1
        ));
    }

    #[tokio::test]
    async fn compact_messages_never_orphans_tool_results_with_keep_recent() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let reg = ToolRegistry::new();
        let plugins = Arc::new(PluginManager::new(2));
        let llm = Arc::new(ScriptedMockLlm::new(vec![]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            plugins,
            Arc::new(RwLock::new(reg)),
        )
        .with_config(EngineConfig {
            compaction_message_threshold: None,
            compaction_keep_recent: 2,
            compaction_target_tokens: 500,
            ..Default::default()
        });

        let plugin_ctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("agent-1"),
            executor_kind: ExecutorKind::Native,
            workspace_root: PathBuf::from("."),
            work_dir: PathBuf::from("."),
            session: session.clone(),
            event_log: log.clone(),
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };

        let c1 = ToolCallId::from_string("c1");
        let c2 = ToolCallId::from_string("c2");
        let assistant_calls = ChatMessage::assistant_tool_calls(
            "",
            vec![
                ToolCallSpec::new(c1.clone(), "t1", json!({})),
                ToolCallSpec::new(c2.clone(), "t2", json!({})),
            ],
        );
        let t1 = ChatMessage::tool_result(c1, "t1", "ok1");
        let t2 = ChatMessage::tool_result(c2, "t2", "ok2");

        // Case 1: [Assistant(tool_calls), Tool, Tool] with keep_recent = 2 -> split_at walks back to 0 -> no-op.
        let mut msgs_no_prefix = vec![assistant_calls.clone(), t1.clone(), t2.clone()];
        engine
            .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs_no_prefix)
            .await
            .unwrap();
        assert_eq!(
            msgs_no_prefix
                .iter()
                .map(|m| m.role)
                .collect::<Vec<_>>(),
            vec![Role::Assistant, Role::Tool, Role::Tool]
        );
        assert!(log.all_events().await.unwrap().is_empty());

        // Case 2: [User, Assistant(tool_calls), Tool, Tool] with keep_recent = 2 -> keeps Assistant+Tool+Tool intact.
        let mut msgs_with_prefix = vec![ChatMessage::user("early"), assistant_calls, t1, t2];
        engine
            .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs_with_prefix)
            .await
            .unwrap();
        let roles: Vec<Role> = msgs_with_prefix.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![Role::System, Role::Assistant, Role::Tool, Role::Tool]
        );
        assert!(msgs_with_prefix[0].content.contains("Compacted 1 earlier messages."));
        assert_eq!(log.all_events().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn compaction_message_threshold_skips_non_shrinking_recompaction() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            vec!["PINNED_RULE".to_owned()],
        ));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SimpleTool {
            name: "read".to_owned(),
            safe: true,
        }))
        .unwrap();

        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "read",
                json!({}),
            )]),
            tool_resp(vec![ToolCallSpec::new(
                ToolCallId::from_string("c2"),
                "read",
                json!({}),
            )]),
            text_resp("done"),
        ]));

        // With pinned_constraints non-empty + keep_recent = 1, compacted size is 3.
        // At messages.len() == 3 (> threshold 2), compaction would produce 3 messages (non-shrinking), so it skips.
        // At messages.len() == 5 (> threshold 2), compaction shrinks 5 -> 3 (1 checkpoint).
        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            Arc::new(PluginManager::new(2)),
            Arc::new(RwLock::new(reg)),
        )
        .with_config(EngineConfig {
            compaction_message_threshold: Some(2),
            compaction_keep_recent: 1,
            compaction_target_tokens: 500,
            ..Default::default()
        });

        let outcome = engine
            .run(make_task("go", BudgetLimits::default()), &make_ctx(session))
            .await
            .unwrap();
        assert!(outcome.verified);

        let checkpoints: Vec<_> = log
            .all_events()
            .await
            .unwrap()
            .into_iter()
            .filter(|e| matches!(e.payload, EventPayload::CompactionCheckpoint { .. }))
            .collect();
        assert_eq!(checkpoints.len(), 1);
    }

    #[tokio::test]
    async fn compaction_token_threshold_is_opt_in_and_strictly_exceeded() {
        let prompt = "旧上下文".repeat(100);
        let latest = ChatMessage::user("Keep this steering message.");
        let task = make_task(&prompt, BudgetLimits::default());
        let threshold = estimate_input_tokens(
            &task.static_system_prefix,
            &[ChatMessage::user(&prompt), latest.clone()],
            [],
        );

        for (ceiling, compacted) in [
            (None, false),
            (Some(threshold), false),
            (Some(threshold - 1), true),
        ] {
            let log = Arc::new(InMemoryEventLog::new());
            let session = Arc::new(DefaultSessionState::new(
                SessionId::new(),
                log.clone(),
                BudgetLimits::default(),
                vec!["Keep pinned rules".to_owned()],
            ));
            session
                .push_steering(SteeringMessage::new(&latest.content, "user"))
                .await
                .unwrap();
            let llm = Arc::new(ScriptedMockLlm::new(vec![text_resp("done")]));
            let engine = HarnessEngine::with_default_dispatcher(
                llm.clone(),
                Arc::new(PluginManager::new(2)),
                Arc::new(RwLock::new(ToolRegistry::new())),
            )
            .with_config(EngineConfig {
                compaction_message_threshold: Some(40),
                compaction_token_threshold: ceiling,
                compaction_keep_recent: 0,
                ..Default::default()
            });

            engine.run(task.clone(), &make_ctx(session)).await.unwrap();
            let requests = llm.requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].messages.last(), Some(&latest));
            let events = log.all_events().await.unwrap();
            let checkpoints: Vec<_> = events
                .iter()
                .filter_map(|event| match &event.payload {
                    EventPayload::CompactionCheckpoint { kept_messages, .. } => Some(kept_messages),
                    _ => None,
                })
                .collect();
            if compacted {
                assert_eq!(checkpoints.len(), 1);
                assert_eq!(checkpoints[0], std::slice::from_ref(&latest));
                assert!(requests[0].messages[0].content.contains("Keep pinned rules"));
                assert!(requests[0].messages[1].content.contains("Compaction summary:"));
                assert!(
                    requests[0].messages.len() > 2,
                    "can shrink tokens while growing the count"
                );
            } else {
                assert!(checkpoints.is_empty());
                assert_eq!(requests[0].messages[0].content, prompt);
            }
        }
    }

    #[tokio::test]
    async fn token_compaction_preserves_recent_tool_pairs_and_skips_non_shrinking_projection() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            vec![],
        ));
        let tool = Arc::new(SimpleTool {
            name: "read".to_owned(),
            safe: true,
        });
        let mut registry = ToolRegistry::new();
        registry.register_builtin(tool).unwrap();
        let old_call = ToolCallSpec::new(
            ToolCallId::from_string("old-call"),
            "read",
            json!({"query": "検索🧪".repeat(100)}),
        );
        let new_call = ToolCallSpec::new(
            ToolCallId::from_string("new-call"),
            "read",
            json!({}),
        );
        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![old_call]),
            tool_resp(vec![new_call.clone()]),
            text_resp("done"),
        ]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            Arc::new(PluginManager::new(2)),
            Arc::new(RwLock::new(registry)),
        )
        .with_config(EngineConfig {
            compaction_token_threshold: Some(100),
            compaction_keep_recent: 1,
            ..Default::default()
        });

        engine
            .run(make_task("go", BudgetLimits::default()), &make_ctx(session))
            .await
            .unwrap();
        let requests = llm.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].messages[0], ChatMessage::user("go"));
        let messages = &requests[2].messages;
        assert_eq!(messages.len(), 3);
        assert!(messages[0].content.contains("Compaction summary:"));
        assert_eq!(messages[1].tool_calls, vec![new_call.clone()]);
        assert_eq!(messages[2].tool_call_id.as_ref(), Some(&new_call.call_id));
        let events = log.all_events().await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event.payload, EventPayload::CompactionCheckpoint { .. }))
                .count(),
            1
        );
    }

    struct AlwaysRetryBeforeModelPlugin {
        meta: PluginMetadata,
    }

    #[async_trait]
    impl HarnessPlugin for AlwaysRetryBeforeModelPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn before_model(
            &self,
            _ctx: &PluginContext,
            _model_ctx: &mut ModelHookContext<'_>,
        ) -> CoreResult<HookDecision> {
            Ok(HookDecision::Retry {
                feedback: "retry before model".to_owned(),
            })
        }
    }

    #[tokio::test]
    async fn before_model_retry_increments_step_and_respects_max_steps() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        let plugins = Arc::new(PluginManager::new(2));
        plugins
            .mount(
                Arc::new(AlwaysRetryBeforeModelPlugin {
                    meta: PluginMetadata {
                        id: "bm-retry".to_owned(),
                        name: "bm-retry".to_owned(),
                        version: "0.1.0".to_owned(),
                        durability: Durability::Substrate,
                        description: "retries before_model".to_owned(),
                    },
                }),
                &mut reg,
            )
            .unwrap();

        let llm = Arc::new(ScriptedMockLlm::new(vec![text_resp("unreachable")]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            plugins,
            Arc::new(RwLock::new(reg)),
        );

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            engine.run(
                make_task(
                    "test",
                    BudgetLimits {
                        max_steps: 2,
                        max_tokens: 500_000,
                        max_wall_secs: 600,
                    },
                ),
                &make_ctx(session.clone()),
            ),
        )
        .await
        .expect("before_model retry must not loop forever")
        .unwrap();

        assert!(!outcome.verified);
        assert_eq!(outcome.steps, 2);
        assert!(matches!(
            outcome.termination,
            RunTermination::BudgetExceeded { .. }
        ));
        assert_eq!(session.status().await, SessionStatus::Failed);
        assert!(llm.requests().is_empty());
    }

    struct ErrorInjectorPlugin {
        meta: PluginMetadata,
        model_err: Option<fn() -> CoreError>,
        tool_err: Option<fn() -> CoreError>,
    }

    #[async_trait]
    impl HarnessPlugin for ErrorInjectorPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn wrap_model_call<'a>(
            &self,
            _ctx: &PluginContext,
            req: LlmRequest,
            next: ModelCallNext<'a>,
        ) -> CoreResult<LlmResponse> {
            if let Some(make_err) = self.model_err {
                return Err(make_err());
            }
            next.call(req).await
        }

        async fn wrap_tool_call<'a>(
            &self,
            _ctx: &PluginContext,
            _tool_ctx: &ToolContext,
            call: ToolCallSpec,
            next: ToolCallNext<'a>,
        ) -> CoreResult<ToolOutput> {
            if let Some(make_err) = self.tool_err {
                return Err(make_err());
            }
            next.call(call).await
        }
    }

    #[tokio::test]
    async fn run_updates_session_status_on_fatal_model_and_tool_errors() {
        struct FatalCase {
            on_model: bool,
            make_err: fn() -> CoreError,
            expected_status: SessionStatus,
        }

        let cases = [
            FatalCase {
                on_model: true,
                make_err: || CoreError::SafetyViolation("blocked model".to_owned()),
                expected_status: SessionStatus::Failed,
            },
            FatalCase {
                on_model: true,
                make_err: || CoreError::Cancelled,
                expected_status: SessionStatus::Cancelled,
            },
            FatalCase {
                on_model: false,
                make_err: || CoreError::SafetyViolation("blocked tool".to_owned()),
                expected_status: SessionStatus::Failed,
            },
            FatalCase {
                on_model: false,
                make_err: || CoreError::Cancelled,
                expected_status: SessionStatus::Cancelled,
            },
        ];

        for case in cases {
            let log = Arc::new(InMemoryEventLog::new());
            let session = Arc::new(DefaultSessionState::new(
                SessionId::new(),
                log,
                BudgetLimits::default(),
                Vec::new(),
            ));
            let mut reg = ToolRegistry::new();
            reg.register_builtin(Arc::new(SimpleTool {
                name: "t1".to_owned(),
                safe: true,
            }))
            .unwrap();

            let plugins = Arc::new(PluginManager::new(2));
            plugins
                .mount(
                    Arc::new(ErrorInjectorPlugin {
                        meta: PluginMetadata {
                            id: "err-inj".to_owned(),
                            name: "err-inj".to_owned(),
                            version: "0.1.0".to_owned(),
                            durability: Durability::Substrate,
                            description: "injects fatal error".to_owned(),
                        },
                        model_err: case.on_model.then_some(case.make_err),
                        tool_err: (!case.on_model).then_some(case.make_err),
                    }),
                    &mut reg,
                )
                .unwrap();

            let llm = Arc::new(ScriptedMockLlm::new(vec![tool_resp(vec![
                ToolCallSpec::new(ToolCallId::from_string("c1"), "t1", json!({})),
            ])]));
            let engine = HarnessEngine::with_default_dispatcher(
                llm,
                plugins,
                Arc::new(RwLock::new(reg)),
            );

            let err = engine
                .run(make_task("go", BudgetLimits::default()), &make_ctx(session.clone()))
                .await
                .unwrap_err();
            match case.expected_status {
                SessionStatus::Cancelled => assert!(matches!(err, CoreError::Cancelled)),
                SessionStatus::Failed => assert!(matches!(err, CoreError::SafetyViolation(_))),
                _ => unreachable!(),
            }
            assert_eq!(session.status().await, case.expected_status);
        }
    }

    #[tokio::test]
    async fn budget_limits_max_tokens_terminates_cleanly() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SimpleTool {
            name: "spin".to_owned(),
            safe: true,
        }))
        .unwrap();

        let loop_call = ToolCallSpec::new(ToolCallId::from_string("c"), "spin", json!({}));
        // Each tool_resp reports 10 input + 5 output = 15 tokens.
        // After 2 calls (30 tokens >= max_tokens 20), 3rd loop iteration terminates.
        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![loop_call.clone()]),
            tool_resp(vec![loop_call.clone()]),
            tool_resp(vec![loop_call]),
        ]));

        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            Arc::new(PluginManager::new(2)),
            Arc::new(RwLock::new(reg)),
        );
        let outcome = engine
            .run(
                make_task(
                    "tokens",
                    BudgetLimits {
                        max_steps: 10,
                        max_tokens: 20,
                        max_wall_secs: 600,
                    },
                ),
                &make_ctx(session.clone()),
            )
            .await
            .unwrap();

        assert!(!outcome.verified);
        assert_eq!(outcome.steps, 2);
        assert_eq!(outcome.usage.total_tokens(), 30);
        assert!(matches!(
            outcome.termination,
            RunTermination::BudgetExceeded { ref reason } if reason.contains("max_tokens")
        ));
        assert_eq!(session.status().await, SessionStatus::Failed);
    }

    #[tokio::test]
    async fn compact_messages_with_keep_recent_zero_does_not_panic() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SimpleTool {
            name: "read".to_owned(),
            safe: true,
        }))
        .unwrap();

        let plugins = Arc::new(PluginManager::new(2));
        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![ToolCallSpec::new(
                ToolCallId::from_string("c_run"),
                "read",
                json!({}),
            )]),
            text_resp("finished"),
        ]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            plugins,
            Arc::new(RwLock::new(reg)),
        )
        .with_config(EngineConfig {
            compaction_message_threshold: Some(1),
            compaction_keep_recent: 0,
            compaction_target_tokens: 500,
            ..Default::default()
        });

        let plugin_ctx = PluginContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("agent-1"),
            executor_kind: ExecutorKind::Native,
            workspace_root: PathBuf::from("."),
            work_dir: PathBuf::from("."),
            session: session.clone(),
            event_log: log.clone(),
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        };

        // 1. Plain conversation messages with keep_recent = 0
        let mut msgs = vec![ChatMessage::user("u1"), ChatMessage::assistant("a1")];
        engine
            .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs)
            .await
            .unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, Role::System);
        assert!(msgs[0].content.contains("Compacted 2 earlier messages."));

        // 2. Trailing tool_calls + tool_result with keep_recent = 0
        let c1 = ToolCallId::from_string("c1");
        let mut tool_msgs = vec![
            ChatMessage::user("u1"),
            ChatMessage::assistant_tool_calls(
                "",
                vec![ToolCallSpec::new(c1.clone(), "read", json!({}))],
            ),
            ChatMessage::tool_result(c1, "read", "ok"),
        ];
        engine
            .compact_messages(&plugin_ctx, session.as_ref(), &mut tool_msgs)
            .await
            .unwrap();
        assert_eq!(tool_msgs.len(), 1);
        assert_eq!(tool_msgs[0].role, Role::System);
        assert!(tool_msgs[0].content.contains("Compacted 3 earlier messages."));

        // 3. Empty message slice with keep_recent = 0 is a clean no-op
        let mut empty_msgs: Vec<ChatMessage> = Vec::new();
        engine
            .compact_messages(&plugin_ctx, session.as_ref(), &mut empty_msgs)
            .await
            .unwrap();
        assert!(empty_msgs.is_empty());

        // 4. End-to-end inside HarnessEngine::run with threshold=1 and keep_recent=0
        let outcome = engine
            .run(make_task("go", BudgetLimits::default()), &make_ctx(session))
            .await
            .unwrap();
        assert!(outcome.verified);
    }

    struct RejectFirstAfterModelPlugin {
        meta: PluginMetadata,
        attempts: Arc<Mutex<usize>>,
        feedback: String,
    }

    #[async_trait]
    impl HarnessPlugin for RejectFirstAfterModelPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn after_model(
            &self,
            _ctx: &PluginContext,
            _resp: &mut LlmResponse,
        ) -> CoreResult<HookDecision> {
            let mut count = self.attempts.lock().unwrap();
            *count += 1;
            if *count == 1 {
                Ok(HookDecision::Retry {
                    feedback: self.feedback.clone(),
                })
            } else {
                Ok(HookDecision::Continue)
            }
        }
    }

    struct ChannelLlm {
        streams: Mutex<VecDeque<crate::LlmStream>>,
    }

    #[async_trait]
    impl LlmProvider for ChannelLlm {
        fn provider_id(&self) -> &str {
            "channel"
        }

        async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
            panic!("the engine must consume stream()")
        }

        async fn stream(&self, _request: LlmRequest) -> CoreResult<crate::LlmStream> {
            self.streams
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| CoreError::Model("test stream exhausted".to_owned()))
        }
    }

    #[tokio::test]
    async fn native_stream_cancellation_and_missing_done_do_not_commit_or_execute() {
        let (cancelled_tx, cancelled_rx) = tokio::sync::mpsc::channel(1);
        let (broken_tx, broken_rx) = tokio::sync::mpsc::channel(1);
        let (success_tx, success_rx) = tokio::sync::mpsc::channel(2);
        let llm = Arc::new(ChannelLlm {
            streams: Mutex::new([cancelled_rx, broken_rx, success_rx].into()),
        });
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let executions = Arc::new(Mutex::new(0));
        let mut tools = ToolRegistry::new();
        tools.register_builtin(Arc::new(CountingTool {
            name: "count".to_owned(),
            executions: executions.clone(),
        })).unwrap();
        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            Arc::new(PluginManager::new(0)),
            Arc::new(RwLock::new(tools)),
        );
        let task = || make_task("run", BudgetLimits::default());
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let mut ctx = make_ctx(session.clone());
        ctx.cancel_rx = Some(cancel_rx);

        cancelled_tx.send(Ok(LlmStreamChunk::TextDelta("partial".to_owned()))).await.unwrap();
        let cancel = async {
            // The single queue slot frees only after the engine receives the delta.
            let _slot = cancelled_tx.reserve().await.unwrap();
            cancel_tx.send(true).unwrap();
        };
        let (outcome, ()) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            async { tokio::join!(engine.run(task(), &ctx), cancel) },
        ).await.unwrap();
        assert!(matches!(outcome, Err(CoreError::Cancelled)));
        assert!(cancelled_tx.is_closed());
        assert_eq!(session.status().await, SessionStatus::Cancelled);

        broken_tx.send(Ok(LlmStreamChunk::ToolCallDelta {
            index: 0,
            call_id: Some("incomplete".to_owned()),
            name: Some("count".to_owned()),
            arguments_delta: r#"{"p":"#.to_owned(),
        })).await.unwrap();
        drop(broken_tx);
        ctx.cancel_rx = None;
        let err = engine.run(task(), &ctx).await.unwrap_err();
        assert!(err.to_string().contains("closed before Done"));
        assert!(!log.all_events().await.unwrap().iter().any(|event| matches!(
            event.payload,
            EventPayload::ModelResponse { .. } | EventPayload::ToolCall { .. }
        )));
        assert_eq!(*executions.lock().unwrap(), 0);

        for text in ["recovered", "duplicate terminal"] {
            success_tx.send(Ok(LlmStreamChunk::Done(text_resp(text)))).await.unwrap();
        }
        assert_eq!(engine.run(task(), &ctx).await.unwrap().final_output, "recovered");
        let head = log.head().await.unwrap().unwrap();
        let lineage = log.lineage(&head).await.unwrap();
        let responses: Vec<_> = lineage.iter().filter_map(|event| {
            if let EventPayload::ModelResponse { content, .. } = &event.payload {
                Some(content.as_str())
            } else {
                None
            }
        }).collect();
        assert_eq!(responses, ["recovered"]);
    }

    #[tokio::test]
    async fn length_stop_never_dispatches_truncated_tool_calls() {
        let executions = Arc::new(Mutex::new(0));
        let mut tools = ToolRegistry::new();
        tools.register_builtin(Arc::new(CountingTool {
            name: "count".to_owned(),
            executions: executions.clone(),
        })).unwrap();
        let mut truncated = tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("cut"),
            "count",
            json!(r#"{"p":"#),
        )]);
        truncated.finish_reason = FinishReason::Length;
        let llm = Arc::new(ScriptedMockLlm::new(vec![truncated, text_resp("recovered")]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            Arc::new(PluginManager::new(0)),
            Arc::new(RwLock::new(tools)),
        );
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        let result = engine.run(make_task("run", BudgetLimits::default()), &make_ctx(session)).await.unwrap();
        assert_eq!(result.final_output, "recovered");
        assert_eq!(*executions.lock().unwrap(), 0);
        assert!(llm.requests()[1].messages.iter().any(|message| {
            message.role == Role::Tool && message.content.contains("output limit")
        }));
    }

    struct CountingTool {
        name: String,
        executions: Arc<Mutex<usize>>,
    }

    #[async_trait]
    impl Tool for CountingTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(&self.name, "counts executions", BTreeMap::new())
        }

        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            *self.executions.lock().unwrap() += 1;
            Ok(ToolOutput::ok("executed"))
        }
    }

    #[tokio::test]
    async fn after_model_retry_with_tool_calls_leaves_no_dangling_tool_calls() {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));

        let tool_execs = Arc::new(Mutex::new(0usize));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(CountingTool {
            name: "alpha".to_owned(),
            executions: Arc::clone(&tool_execs),
        }))
        .unwrap();
        reg.register_builtin(Arc::new(CountingTool {
            name: "beta".to_owned(),
            executions: Arc::clone(&tool_execs),
        }))
        .unwrap();

        let plugins = Arc::new(PluginManager::new(2));
        plugins
            .mount(
                Arc::new(RejectFirstAfterModelPlugin {
                    meta: PluginMetadata {
                        id: "am-retry".to_owned(),
                        name: "am-retry".to_owned(),
                        version: "0.1.0".to_owned(),
                        durability: Durability::Substrate,
                        description: "rejects first model response".to_owned(),
                    },
                    attempts: Arc::new(Mutex::new(0)),
                    feedback: "invalid tool arguments, retry".to_owned(),
                }),
                &mut reg,
            )
            .unwrap();

        let c1 = ToolCallId::from_string("call-a");
        let c2 = ToolCallId::from_string("call-b");
        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![
                ToolCallSpec::new(c1.clone(), "alpha", json!({"n": 1})),
                ToolCallSpec::new(c2.clone(), "beta", json!({"n": 2})),
            ]),
            text_resp("recovered without invalid tool call"),
        ]));

        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            plugins,
            Arc::new(RwLock::new(reg)),
        );
        let outcome = engine
            .run(
                make_task("run task", BudgetLimits::default()),
                &make_ctx(session.clone()),
            )
            .await
            .unwrap();

        assert!(outcome.verified);
        assert_eq!(session.status().await, SessionStatus::Completed);
        assert_eq!(*tool_execs.lock().unwrap(), 0);

        let reqs = llm.requests();
        assert_eq!(reqs.len(), 2);
        let retry_msgs = &reqs[1].messages;
        let roles: Vec<Role> = retry_msgs.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![Role::User, Role::Assistant, Role::Tool, Role::Tool, Role::User]
        );

        // Verify no Assistant(tool_calls) is followed by a non-Tool message without matching ToolResults
        for (idx, msg) in retry_msgs.iter().enumerate() {
            if msg.role == Role::Assistant && !msg.tool_calls.is_empty() {
                let expected_ids: Vec<&ToolCallId> =
                    msg.tool_calls.iter().map(|c| &c.call_id).collect();
                let mut seen_ids = Vec::new();
                for next_msg in &retry_msgs[idx + 1..] {
                    if next_msg.role != Role::Tool {
                        break;
                    }
                    seen_ids.push(
                        next_msg
                            .tool_call_id
                            .as_ref()
                            .expect("tool result must carry tool_call_id"),
                    );
                }
                assert_eq!(seen_ids, expected_ids);
            }
        }

        assert_eq!(retry_msgs[2].content, "Rejected by after_model hook");
        assert_eq!(retry_msgs[3].content, "Rejected by after_model hook");
        assert_eq!(retry_msgs[4].content, "invalid tool arguments, retry");

        let events = log.all_events().await.unwrap();
        let responses: Vec<_> = events.iter().filter_map(|event| match &event.payload {
            EventPayload::ModelResponse { content, .. } => Some(content.as_str()),
            _ => None,
        }).collect();
        assert_eq!(responses, ["recovered without invalid tool call"]);
        let rejected_results: Vec<_> = events
            .iter()
            .filter(|e| {
                matches!(
                    &e.payload,
                    EventPayload::ToolResult { output, .. }
                        if output.is_error && output.content == "Rejected by after_model hook"
                )
            })
            .collect();
        assert_eq!(rejected_results.len(), 2);
    }

    #[derive(Clone, Copy)]
    enum HookFailureStage {
        BeforeAgent,
        PreCompactBlock,
        BeforeModelCancelled,
        AfterModel,
        OnStop,
        AfterAgentCancelled,
    }

    struct MultiStageFailurePlugin {
        meta: PluginMetadata,
        stage: HookFailureStage,
    }

    #[async_trait]
    impl HarnessPlugin for MultiStageFailurePlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn before_agent(
            &self,
            _ctx: &PluginContext,
            _start_ctx: &mut AgentStartContext,
        ) -> CoreResult<HookDecision> {
            if matches!(self.stage, HookFailureStage::BeforeAgent) {
                return Err(CoreError::plugin("hook-fail", "before_agent boom"));
            }
            Ok(HookDecision::Continue)
        }

        async fn pre_compact(
            &self,
            _ctx: &PluginContext,
            _compact_ctx: &mut CompactContext,
        ) -> CoreResult<HookDecision> {
            if matches!(self.stage, HookFailureStage::PreCompactBlock) {
                return Ok(HookDecision::Block {
                    reason: "cannot compact".to_owned(),
                });
            }
            Ok(HookDecision::Continue)
        }

        async fn before_model(
            &self,
            _ctx: &PluginContext,
            _model_ctx: &mut ModelHookContext<'_>,
        ) -> CoreResult<HookDecision> {
            if matches!(self.stage, HookFailureStage::BeforeModelCancelled) {
                return Err(CoreError::Cancelled);
            }
            Ok(HookDecision::Continue)
        }

        async fn after_model(
            &self,
            _ctx: &PluginContext,
            _resp: &mut LlmResponse,
        ) -> CoreResult<HookDecision> {
            if matches!(self.stage, HookFailureStage::AfterModel) {
                return Err(CoreError::plugin("hook-fail", "after_model boom"));
            }
            Ok(HookDecision::Continue)
        }

        async fn on_stop(
            &self,
            _ctx: &PluginContext,
            _stop_ctx: &StopContext,
        ) -> CoreResult<HookDecision> {
            if matches!(self.stage, HookFailureStage::OnStop) {
                return Err(CoreError::plugin("hook-fail", "on_stop boom"));
            }
            Ok(HookDecision::Continue)
        }

        async fn after_agent(
            &self,
            _ctx: &PluginContext,
            _outcome: &mut AgentRunOutcome,
        ) -> CoreResult<()> {
            if matches!(self.stage, HookFailureStage::AfterAgentCancelled) {
                return Err(CoreError::Cancelled);
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn fatal_hook_errors_and_pre_compact_block_update_session_status() {
        let cases = [
            (HookFailureStage::BeforeAgent, SessionStatus::Failed),
            (HookFailureStage::PreCompactBlock, SessionStatus::Failed),
            (HookFailureStage::BeforeModelCancelled, SessionStatus::Cancelled),
            (HookFailureStage::AfterModel, SessionStatus::Failed),
            (HookFailureStage::OnStop, SessionStatus::Failed),
            (HookFailureStage::AfterAgentCancelled, SessionStatus::Cancelled),
        ];

        for (stage, expected_status) in cases {
            let log = Arc::new(InMemoryEventLog::new());
            let session = Arc::new(DefaultSessionState::new(
                SessionId::new(),
                log,
                BudgetLimits::default(),
                Vec::new(),
            ));
            let mut reg = ToolRegistry::new();
            reg.register_builtin(Arc::new(SimpleTool {
                name: "t1".to_owned(),
                safe: true,
            }))
            .unwrap();

            let plugins = Arc::new(PluginManager::new(2));
            plugins
                .mount(
                    Arc::new(MultiStageFailurePlugin {
                        meta: PluginMetadata {
                            id: "hook-fail".to_owned(),
                            name: "hook-fail".to_owned(),
                            version: "0.1.0".to_owned(),
                            durability: Durability::Substrate,
                            description: "injects hook failures".to_owned(),
                        },
                        stage,
                    }),
                    &mut reg,
                )
                .unwrap();

            // PreCompactBlock needs >threshold messages & shrinking compaction:
            // Turn 1 -> len 1; Turn 2 -> len 3; Turn 3 -> len 5 > threshold 3 (min_projected_len=3 < 5 -> triggers pre_compact).
            let llm = Arc::new(ScriptedMockLlm::new(vec![
                tool_resp(vec![ToolCallSpec::new(
                    ToolCallId::from_string("c1"),
                    "t1",
                    json!({}),
                )]),
                tool_resp(vec![ToolCallSpec::new(
                    ToolCallId::from_string("c2"),
                    "t1",
                    json!({}),
                )]),
                text_resp("done"),
            ]));
            let engine = HarnessEngine::with_default_dispatcher(
                llm,
                plugins,
                Arc::new(RwLock::new(reg)),
            )
            .with_config(EngineConfig {
                compaction_message_threshold: Some(3),
                compaction_keep_recent: 1,
                compaction_target_tokens: 500,
                ..Default::default()
            });

            let err = engine
                .run(
                    make_task("test", BudgetLimits::default()),
                    &make_ctx(session.clone()),
                )
                .await
                .unwrap_err();

            match stage {
                HookFailureStage::PreCompactBlock => assert!(matches!(
                    err,
                    CoreError::HookBlocked {
                        stage: HookStage::PreCompact,
                        ..
                    }
                )),
                HookFailureStage::BeforeModelCancelled | HookFailureStage::AfterAgentCancelled => {
                    assert!(matches!(err, CoreError::Cancelled));
                }
                HookFailureStage::BeforeAgent
                | HookFailureStage::AfterModel
                | HookFailureStage::OnStop => {
                    assert!(matches!(err, CoreError::Plugin { .. }));
                }
            }
            assert_eq!(session.status().await, expected_status);
        }
    }

    #[tokio::test]
    async fn after_agent_runs_on_mid_run_errors_with_unverified_outcome_and_no_double_run() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct CleanupObserverPlugin {
            meta: PluginMetadata,
            after_calls: AtomicUsize,
            saw_verified: AtomicBool,
            fail_on_after: bool,
        }

        #[async_trait]
        impl HarnessPlugin for CleanupObserverPlugin {
            fn metadata(&self) -> &PluginMetadata {
                &self.meta
            }

            async fn after_agent(
                &self,
                _ctx: &PluginContext,
                outcome: &mut AgentRunOutcome,
            ) -> CoreResult<()> {
                self.after_calls.fetch_add(1, Ordering::SeqCst);
                self.saw_verified.store(outcome.verified, Ordering::SeqCst);
                if self.fail_on_after {
                    return Err(CoreError::plugin("cleanup-observer", "after boom"));
                }
                Ok(())
            }
        }

        // Case 1: SafetyViolation during tool execution still awaits after_agent with verified=false
        struct SafetyViolatingTool;
        #[async_trait]
        impl Tool for SafetyViolatingTool {
            fn spec(&self) -> ToolSpec {
                ToolSpec::new("danger", "boom", BTreeMap::new())
            }
            async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
                Err(CoreError::SafetyViolation("blocked path".to_owned()))
            }
        }

        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SafetyViolatingTool)).unwrap();
        let observer = Arc::new(CleanupObserverPlugin {
            meta: PluginMetadata {
                id: "cleanup-observer".to_owned(),
                name: "cleanup-observer".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "observes after_agent".to_owned(),
            },
            after_calls: AtomicUsize::new(0),
            saw_verified: AtomicBool::new(true),
            fail_on_after: true,
        });
        let plugins = Arc::new(PluginManager::new(2));
        plugins.mount(observer.clone(), &mut reg).unwrap();
        let llm = Arc::new(ScriptedMockLlm::new(vec![tool_resp(vec![
            ToolCallSpec::new(ToolCallId::from_string("c1"), "danger", json!({})),
        ])]));
        let engine =
            HarnessEngine::with_default_dispatcher(llm, plugins, Arc::new(RwLock::new(reg)));
        let err = engine
            .run(make_task("test", BudgetLimits::default()), &make_ctx(session))
            .await
            .unwrap_err();
        // Original SafetyViolation is NOT masked by after_agent's error
        assert!(matches!(err, CoreError::SafetyViolation(_)));
        assert_eq!(observer.after_calls.load(Ordering::SeqCst), 1);
        assert!(!observer.saw_verified.load(Ordering::SeqCst));

        // Case 2: after_agent failing on Ok path is NOT called a second time
        let log2 = Arc::new(InMemoryEventLog::new());
        let session2 = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log2,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg2 = ToolRegistry::new();
        let observer2 = Arc::new(CleanupObserverPlugin {
            meta: PluginMetadata {
                id: "cleanup-observer".to_owned(),
                name: "cleanup-observer".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "observes after_agent".to_owned(),
            },
            after_calls: AtomicUsize::new(0),
            saw_verified: AtomicBool::new(false),
            fail_on_after: true,
        });
        let plugins2 = Arc::new(PluginManager::new(2));
        plugins2.mount(observer2.clone(), &mut reg2).unwrap();
        let llm2 = Arc::new(ScriptedMockLlm::new(vec![text_resp("ok")]));
        let engine2 =
            HarnessEngine::with_default_dispatcher(llm2, plugins2, Arc::new(RwLock::new(reg2)));
        let err2 = engine2
            .run(
                make_task("test", BudgetLimits::default()),
                &make_ctx(session2),
            )
            .await
            .unwrap_err();
        assert!(matches!(err2, CoreError::Plugin { .. }));
        assert_eq!(observer2.after_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn after_agent_mutation_sets_failed_status_and_runs_before_set_status_errors() {
        use crate::types::{BudgetUsage, EventId};
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct AfterAgentMutatorPlugin {
            meta: PluginMetadata,
            after_calls: AtomicUsize,
            flip_verified: bool,
        }

        #[async_trait]
        impl HarnessPlugin for AfterAgentMutatorPlugin {
            fn metadata(&self) -> &PluginMetadata {
                &self.meta
            }

            async fn after_agent(
                &self,
                _ctx: &PluginContext,
                outcome: &mut AgentRunOutcome,
            ) -> CoreResult<()> {
                self.after_calls.fetch_add(1, Ordering::SeqCst);
                if self.flip_verified {
                    outcome.verified = false;
                    outcome.termination = RunTermination::Blocked {
                        reason: "post-run after_agent rejection".to_owned(),
                    };
                }
                Ok(())
            }
        }

        // Case (a): when after_agent flips outcome.verified = false, session.status() == Failed
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        let mutator = Arc::new(AfterAgentMutatorPlugin {
            meta: PluginMetadata {
                id: "after-mutator".to_owned(),
                name: "after-mutator".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "flips outcome.verified in after_agent".to_owned(),
            },
            after_calls: AtomicUsize::new(0),
            flip_verified: true,
        });
        let plugins = Arc::new(PluginManager::new(2));
        plugins.mount(mutator.clone(), &mut reg).unwrap();
        let llm = Arc::new(ScriptedMockLlm::new(vec![text_resp("ok")]));
        let engine =
            HarnessEngine::with_default_dispatcher(llm, plugins, Arc::new(RwLock::new(reg)));

        let outcome = engine
            .run(
                make_task("test", BudgetLimits::default()),
                &make_ctx(session.clone()),
            )
            .await
            .unwrap();
        assert!(!outcome.verified);
        assert!(matches!(
            outcome.termination,
            RunTermination::Blocked { .. }
        ));
        assert_eq!(mutator.after_calls.load(Ordering::SeqCst), 1);
        assert_eq!(session.status().await, SessionStatus::Failed);

        // Case (b): when set_status fails after after_agent, after_agent still ran (once)
        struct FailingFinalSetStatusSession {
            inner: DefaultSessionState,
            status_calls: Mutex<Vec<SessionStatus>>,
        }

        #[async_trait]
        impl SessionState for FailingFinalSetStatusSession {
            fn session_id(&self) -> &SessionId {
                self.inner.session_id()
            }
            fn event_log(&self) -> Arc<dyn EventLog> {
                self.inner.event_log()
            }
            async fn status(&self) -> SessionStatus {
                self.inner.status().await
            }
            async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
                self.status_calls.lock().unwrap().push(status);
                if status == SessionStatus::Completed {
                    return Err(CoreError::InvalidState(
                        "simulated set_status failure".to_owned(),
                    ));
                }
                self.inner.set_status(status).await
            }
            async fn head_event(&self) -> CoreResult<Option<EventId>> {
                self.inner.head_event().await
            }
            async fn append_event(&self, event: EventEnvelope) -> CoreResult<EventId> {
                self.inner.append_event(event).await
            }
            async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
                self.inner.rollback_to(event_id).await
            }
            async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
                self.inner.enqueue_followup(task).await
            }
            async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
                self.inner.pop_followup().await
            }
            async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
                self.inner.push_steering(msg).await
            }
            async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
                self.inner.drain_steering().await
            }
            async fn budget_limits(&self) -> BudgetLimits {
                self.inner.budget_limits().await
            }
            async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()> {
                self.inner.set_budget_limits(limits).await
            }
            async fn budget_usage(&self) -> BudgetUsage {
                self.inner.budget_usage().await
            }
            async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()> {
                self.inner.record_usage(usage).await
            }
            async fn increment_step(&self) -> CoreResult<usize> {
                self.inner.increment_step().await
            }
            async fn pinned_constraints(&self) -> Vec<String> {
                self.inner.pinned_constraints().await
            }
            async fn pin_constraint(&self, rule: String) -> CoreResult<()> {
                self.inner.pin_constraint(rule).await
            }
        }

        let log2 = Arc::new(InMemoryEventLog::new());
        let session2 = Arc::new(FailingFinalSetStatusSession {
            inner: DefaultSessionState::new(
                SessionId::new(),
                log2,
                BudgetLimits::default(),
                Vec::new(),
            ),
            status_calls: Mutex::new(Vec::new()),
        });
        let mut reg2 = ToolRegistry::new();
        let observer = Arc::new(AfterAgentMutatorPlugin {
            meta: PluginMetadata {
                id: "after-observer".to_owned(),
                name: "after-observer".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "observes after_agent before set_status".to_owned(),
            },
            after_calls: AtomicUsize::new(0),
            flip_verified: false,
        });
        let plugins2 = Arc::new(PluginManager::new(2));
        plugins2.mount(observer.clone(), &mut reg2).unwrap();
        let llm2 = Arc::new(ScriptedMockLlm::new(vec![text_resp("ok")]));
        let engine2 =
            HarnessEngine::with_default_dispatcher(llm2, plugins2, Arc::new(RwLock::new(reg2)));

        let err = engine2
            .run(
                make_task("test", BudgetLimits::default()),
                &make_ctx(session2.clone()),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidState(_)));
        assert_eq!(observer.after_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *session2.status_calls.lock().unwrap(),
            vec![
                SessionStatus::Active,
                SessionStatus::Completed,
                SessionStatus::Failed,
            ]
        );
        assert_eq!(session2.status().await, SessionStatus::Failed);
    }
}
