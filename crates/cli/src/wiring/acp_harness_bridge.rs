//! Outer-loop harness bridge bringing QioQio's plugin stack (`M02`, `M05`, `M15`, `M16`, `M17`,
//! `SemanticSieve`, and reasoning thought watchdog) to external ACP executors without touching
//! `crates/core/` or leaking plugin dependencies into `qioqio-adapters`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_adapters::{AcpEventObserver, AcpObservedEvent, AcpSupervisorAction};
use qioqio_core::{
    AgentRunOutcome, AgentStartContext, AgentTask, ChatMessage, EventEnvelope, EventPayload,
    ExecutionContext, ExecutorKind, HarnessPlugin, HookDecision, ModelHookContext, PluginContext,
    StopContext, ToolCallId, ToolCallSpec, ToolContext,
};
use qioqio_plugins::m02_progressive_skills::ProgressiveSkillsPlugin;
use qioqio_plugins::m05_context_hygiene::{ContextHygienePlugin, digest as m05_digest};
use qioqio_plugins::m15_fact_cloud::FactCloudPlugin;
use qioqio_plugins::m16_asset_space::AssetSpacePlugin;
use qioqio_plugins::m17_radix_control::{ExternalSteeringKind, RadixControlPlugin};
use qioqio_plugins::state_bridge::DigestAnchorProvider;
use qioqio_profiles::ProfileConfig;
use serde_json::{Value, json};

const DEFAULT_MAX_OUTER_INTERVENTIONS: usize = 12;
const DEFAULT_ROLLOVER_MIN_TOOL_STEPS: usize = 2;
const DEFAULT_STEER_COOLDOWN_SECS: u64 = 90;
const DEFAULT_STEER_MIN_TOOL_STEPS: usize = 8;
const DEFAULT_STEER_MIN_STAGNATION_STEPS: usize = 12;

fn should_hard_cancel_for_directive(kind: ExternalSteeringKind) -> bool {
    // Passive prior-session reference recall should enrich zero-cost Native `before_model`
    // prompts rather than hard-cancelling a live streaming ACP turn.
    !matches!(kind, ExternalSteeringKind::PassiveFactRecall)
}

fn summarize_steering_reason(steering_msg: &str) -> String {
    let first_line = steering_msg
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("steering");
    let mut excerpt: String = first_line.chars().take(160).collect();
    if first_line.chars().count() > 160 {
        excerpt.push('…');
    }
    format!("m17_radix_steering: {excerpt}")
}

/// Normalizes external ACP tool names (e.g., `Read`, `Bash`, `mcp__qioqio-harness__fact_search`)
/// into canonical QioQio tool names so M17 passive observation and M05 inspected-file tracking
/// work uniformly across CodeBuddy, Claude Code, Codex, Antigravity, and Pi.
pub(crate) fn normalize_acp_tool_name(raw: &str) -> String {
    let trimmed = raw.trim();
    // Some ACP agents (e.g. CodeBuddy) include arguments in the display title such as
    // `Read /path/to/file.py` or `Find \`*.py\``; extract the leading tool verb when there
    // is whitespace so M17 and M05 classify it accurately.
    let head = trimmed.split_whitespace().next().unwrap_or(trimmed);
    let stripped = if let Some(rest) = head.strip_prefix("mcp__") {
        rest.split_once("__").map_or(rest, |(_, tail)| tail)
    } else if let Some((_, tail)) = head.rsplit_once('/') {
        tail
    } else {
        head
    };
    let lower = stripped.to_ascii_lowercase();
    match lower.as_str() {
        "read" | "read_file" | "readfile" | "read_text_file" | "view_file" | "file_read" => {
            "read".to_owned()
        }
        "grep" | "grep_search" | "search_files" | "ripgrep" | "rg" | "content_search" => {
            "grep".to_owned()
        }
        "glob" | "glob_files" | "find" | "find_files" | "list_dir" | "list_directory" | "ls" => {
            "glob".to_owned()
        }
        "bash" | "bash_pty" | "shell" | "execute_command" | "run_command" | "terminal"
        | "exec_command" => "bash".to_owned(),
        "write" | "write_file" | "writefile" | "write_to_file" | "create_file" => {
            "write".to_owned()
        }
        "edit" | "edit_file" | "editfile" | "replace_in_file" | "multi_edit" | "multiedit"
        | "str_replace_editor" | "patch_file" => "edit".to_owned(),
        "toolsearch" | "tool_search" => "tool_search".to_owned(),
        _ => lower,
    }
}

/// Outer-loop configuration extracted cleanly from the active profile and environment.
#[derive(Clone, Debug)]
pub(crate) struct AcpOuterLoopConfig {
    pub compaction_max_tokens: usize,
    pub thought_max_chars: usize,
    pub thought_max_secs: u64,
    pub max_interventions: usize,
    pub rollover_min_tool_steps: usize,
    pub steer_cooldown_secs: u64,
    pub steer_min_tool_steps: usize,
    pub steer_min_stagnation_steps: usize,
}

impl AcpOuterLoopConfig {
    pub(crate) fn from_profile(
        profile: &ProfileConfig,
        thought_max_chars: usize,
        thought_max_secs: u64,
    ) -> Self {
        let m05_enabled = profile
            .plugins
            .effective_enabled()
            .iter()
            .any(|id| id == "m05_context_hygiene");
        let compaction_max_tokens = if m05_enabled {
            profile
                .plugins
                .config
                .m05_context_hygiene
                .compaction_max_tokens
                .unwrap_or(0) as usize
        } else {
            0
        };
        let env_thought_chars = std::env::var("QIOQIO_ACP_THOUGHT_MAX_CHARS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok());
        let env_thought_secs = std::env::var("QIOQIO_ACP_THOUGHT_MAX_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok());
        let env_rollover_min_steps = std::env::var("QIOQIO_ACP_ROLLOVER_MIN_STEPS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok());
        let env_steer_cooldown = std::env::var("QIOQIO_ACP_STEER_COOLDOWN_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok());
        let env_steer_min_steps = std::env::var("QIOQIO_ACP_STEER_MIN_STEPS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok());
        let env_steer_min_stagnation = std::env::var("QIOQIO_ACP_STEER_MIN_STAGNATION_STEPS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok());
        Self {
            compaction_max_tokens,
            thought_max_chars: env_thought_chars.unwrap_or(thought_max_chars),
            thought_max_secs: env_thought_secs.unwrap_or(thought_max_secs),
            max_interventions: DEFAULT_MAX_OUTER_INTERVENTIONS,
            rollover_min_tool_steps: env_rollover_min_steps
                .unwrap_or(DEFAULT_ROLLOVER_MIN_TOOL_STEPS),
            steer_cooldown_secs: env_steer_cooldown.unwrap_or(DEFAULT_STEER_COOLDOWN_SECS),
            steer_min_tool_steps: env_steer_min_steps.unwrap_or(DEFAULT_STEER_MIN_TOOL_STEPS),
            steer_min_stagnation_steps: env_steer_min_stagnation
                .unwrap_or(DEFAULT_STEER_MIN_STAGNATION_STEPS),
        }
    }
}

#[derive(Default)]
struct SupervisorMutableState {
    runtime_ctx: Option<ExecutionContext>,
    user_goal: String,
    in_flight_calls: HashMap<String, (String, Value)>,
    tool_steps_since_rollover: usize,
    tool_steps_since_steer: usize,
    last_steer_at: Option<Instant>,
    rollover_count: usize,
    intervention_count: usize,
    thought_chars_in_burst: usize,
    thought_burst_started: Option<Instant>,
    last_context_used: u64,
    saw_provider_usage: bool,
    pending_action: Option<AcpSupervisorAction>,
}

/// Bridges QioQio's live plugin instances into external ACP execution:
/// - Pre-turn `M02`/`M15`/`M16`/`M17` `before_agent` + Turn-0 `SemanticSieve` recall injection.
/// - Live `AcpEventObserver` feeding `M17` passive observation/steering, `M05` external session
///   rollover (`session/new` handoff), and `ReasoningPhaseGuard` thought-burst cancellation.
/// - Post-run `M17`/`M15` `after_agent` (asset sync + `SemanticSieve` fact distillation).
pub(crate) struct AcpOuterLoopBridge {
    config: AcpOuterLoopConfig,
    progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
    context_hygiene: Option<Arc<ContextHygienePlugin>>,
    fact_cloud: Option<Arc<FactCloudPlugin>>,
    asset_space: Option<Arc<AssetSpacePlugin>>,
    radix_control: Option<Arc<RadixControlPlugin>>,
    state: Arc<StdMutex<SupervisorMutableState>>,
}

impl AcpOuterLoopBridge {
    pub(crate) fn new(
        config: AcpOuterLoopConfig,
        progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
        context_hygiene: Option<Arc<ContextHygienePlugin>>,
        fact_cloud: Option<Arc<FactCloudPlugin>>,
        asset_space: Option<Arc<AssetSpacePlugin>>,
        radix_control: Option<Arc<RadixControlPlugin>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            progressive_skills,
            context_hygiene,
            fact_cloud,
            asset_space,
            radix_control,
            state: Arc::new(StdMutex::new(SupervisorMutableState::default())),
        })
    }

    pub(crate) fn has_live_supervision(&self) -> bool {
        self.radix_control.is_some()
            || self.config.compaction_max_tokens > 0
            || self.config.thought_max_chars > 0
            || self.config.thought_max_secs > 0
    }

    pub(crate) fn max_interventions(&self) -> usize {
        self.config.max_interventions
    }

    fn build_plugin_context(ctx: &ExecutionContext) -> PluginContext {
        let mut metadata = BTreeMap::new();
        if let Some(dir) = ctx.env.get("QIOQIO_ASSET_SESSION_DIR") {
            metadata.insert("asset_session_dir".to_owned(), json!(dir));
        }
        if let Some(dir) = ctx.env.get("QIOQIO_SESSION_DIR") {
            metadata.insert("session_dir".to_owned(), json!(dir));
        }
        PluginContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            executor_kind: ExecutorKind::Acp {
                adapter: "acp-outer-loop".to_owned(),
            },
            workspace_root: ctx.workspace_root.clone(),
            work_dir: ctx.work_dir.clone(),
            session: Arc::clone(&ctx.session),
            event_log: Arc::clone(&ctx.event_log),
            blackboard: Arc::clone(&ctx.blackboard),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            metadata,
        }
    }

    fn build_tool_context(ctx: &ExecutionContext) -> ToolContext {
        ToolContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            workspace_root: ctx.workspace_root.clone(),
            work_dir: ctx.work_dir.clone(),
            read_only: false,
            env: ctx.env.clone(),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            cancel: ctx.cancel_rx.clone(),
            tool_runner: None,
        }
    }

    /// Runs `before_agent` + Turn-0 pre-recall (`M02`, `M15`+`SemanticSieve`, `M16`, `M17`),
    /// attaches recalled context to `task.static_system_prefix`, and primes live supervision.
    pub(crate) async fn prepare_initial_task(
        &self,
        task: &mut AgentTask,
        ctx: &ExecutionContext,
    ) {
        {
            if let Ok(mut st) = self.state.lock() {
                st.runtime_ctx = Some(ctx.clone());
                st.user_goal = task.prompt.clone();
                st.in_flight_calls.clear();
                st.tool_steps_since_rollover = 0;
                st.tool_steps_since_steer = 0;
                st.last_steer_at = None;
                st.thought_chars_in_burst = 0;
                st.thought_burst_started = None;
                st.pending_action = None;
            }
        }

        let pctx = Self::build_plugin_context(ctx);
        let mut start = AgentStartContext {
            static_system_prefix: task.static_system_prefix.clone(),
            work_dir: ctx.work_dir.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            env: ctx.env.clone(),
            metadata: task.metadata.clone(),
        };

        let ordered_plugins: Vec<Arc<dyn HarnessPlugin>> = [
            self.progressive_skills
                .as_ref()
                .map(|p| Arc::clone(p) as Arc<dyn HarnessPlugin>),
            self.fact_cloud
                .as_ref()
                .map(|p| Arc::clone(p) as Arc<dyn HarnessPlugin>),
            self.asset_space
                .as_ref()
                .map(|p| Arc::clone(p) as Arc<dyn HarnessPlugin>),
            self.radix_control
                .as_ref()
                .map(|p| Arc::clone(p) as Arc<dyn HarnessPlugin>),
        ]
        .into_iter()
        .flatten()
        .collect();

        for plugin in &ordered_plugins {
            if let Err(err) = plugin.before_agent(&pctx, &mut start).await {
                tracing::warn!(
                    plugin = plugin.metadata().id,
                    error = %err,
                    "ACP outer-loop before_agent hook failed"
                );
            }
        }

        // Collect Turn-0 injected context (M02 skill index, M15 cold-start catalog +
        // SemanticSieve pre-recall, M16 session asset index) via standard `before_model`.
        let mut messages = vec![ChatMessage::user(task.prompt.clone())];
        let tools = Vec::new();
        let static_prefix = start.static_system_prefix;
        let pinned_constraints = ctx.session.pinned_constraints().await;
        let mut visible_tool_mask: Option<BTreeSet<String>> = None;
        let pre_model_plugins: Vec<Arc<dyn HarnessPlugin>> = [
            self.progressive_skills
                .as_ref()
                .map(|p| Arc::clone(p) as Arc<dyn HarnessPlugin>),
            self.fact_cloud
                .as_ref()
                .map(|p| Arc::clone(p) as Arc<dyn HarnessPlugin>),
            self.asset_space
                .as_ref()
                .map(|p| Arc::clone(p) as Arc<dyn HarnessPlugin>),
        ]
        .into_iter()
        .flatten()
        .collect();

        for plugin in &pre_model_plugins {
            let mut mctx = ModelHookContext {
                step: 0,
                static_system_prefix: &static_prefix,
                messages: &mut messages,
                tools: &tools,
                visible_tool_mask: &mut visible_tool_mask,
                pinned_constraints: &pinned_constraints,
                role: &task.role,
            };
            if let Err(err) = plugin.before_model(&pctx, &mut mctx).await {
                tracing::warn!(
                    plugin = plugin.metadata().id,
                    error = %err,
                    "ACP outer-loop Turn-0 before_model pre-recall failed"
                );
            }
        }

        let injected_blocks: Vec<String> = messages
            .into_iter()
            .skip(1)
            .map(|m| m.content)
            .filter(|c| !c.trim().is_empty())
            .collect();

        if !static_prefix.is_empty() {
            task.static_system_prefix = static_prefix;
        }
        if !injected_blocks.is_empty() {
            let block = format!(
                "[QioQio Harness Pre-Recalled Context]\n{}",
                injected_blocks.join("\n\n")
            );
            if task.static_system_prefix.is_empty() {
                task.static_system_prefix = block;
            } else {
                task.static_system_prefix.push_str("\n\n");
                task.static_system_prefix.push_str(&block);
            }
        }

        // Ensure persistent ACP session is active whenever outer-loop steering/rollover is enabled
        // so interventions reuse the live subprocess seamlessly.
        if self.has_live_supervision() {
            task.metadata
                .insert("persistent_session".to_owned(), json!(true));
        }
    }

    /// Resets per-turn transient counters before executing a steered or rolled-over ACP turn.
    pub(crate) fn begin_next_turn(&self, ctx: &ExecutionContext, is_rollover: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.runtime_ctx = Some(ctx.clone());
            st.in_flight_calls.clear();
            st.thought_chars_in_burst = 0;
            st.thought_burst_started = None;
            st.pending_action = None;
            if is_rollover {
                st.tool_steps_since_rollover = 0;
                st.tool_steps_since_steer = 0;
                st.last_context_used = 0;
                st.rollover_count = st.rollover_count.saturating_add(1);
            } else {
                st.tool_steps_since_steer = 0;
            }
        }
    }

    pub(crate) fn take_pending_action(&self) -> Option<AcpSupervisorAction> {
        self.state
            .lock()
            .ok()
            .and_then(|mut st| st.pending_action.take())
    }

    /// Builds a genuine M05 Compaction Checkpoint digest (including `[Already Inspected Files]`,
    /// M17->M16 asset sync, and SemanticSieve asset reranking), persists `CompactionCheckpoint`
    /// to `events.jsonl`, and returns the handoff prompt for a fresh `session/new`.
    pub(crate) async fn build_m05_rollover_handoff(
        &self,
        base_prompt: &str,
        ctx: &ExecutionContext,
        reason: &str,
    ) -> String {
        let pctx = Self::build_plugin_context(ctx);
        let mut provider_anchors = Vec::new();
        // Order matters: M17 anchor syncs open frontier & verified assets into M16 first,
        // then M16 renders the structured Asset Space anchor (with optional SemanticSieve reranking).
        if let Some(m17) = &self.radix_control
            && let Ok(Some(anchor)) = m17.render_digest_anchor(&pctx).await
        {
            provider_anchors.push(anchor);
        }
        if let Some(m16) = &self.asset_space
            && let Ok(Some(anchor)) = m16.render_digest_anchor(&pctx).await
        {
            provider_anchors.push(anchor);
        }
        if let Some(m15) = &self.fact_cloud
            && let Ok(Some(anchor)) = m15.render_digest_anchor(&pctx).await
        {
            provider_anchors.push(anchor);
        }

        let events = match ctx.session.head_event().await.ok().flatten() {
            Some(head) => ctx.event_log.lineage(&head).await.unwrap_or_default(),
            None => ctx.event_log.all_events().await.unwrap_or_default(),
        };
        let compacted_events = events.len();
        let messages = reconstruct_messages_from_events(&events);
        let summary = m05_digest::build_compaction_digest_full(
            &messages,
            0,
            Some(base_prompt),
            ctx.blackboard.as_ref(),
            &provider_anchors,
            None,
        )
        .await;

        let pruned_up_to = ctx
            .session
            .head_event()
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| qioqio_core::EventId::from_string("acp-rollover-root"));
        let pinned_joined = ctx.session.pinned_constraints().await.join("\n");
        let pinned_hash = qioqio_core::fnv1a_hex(pinned_joined.as_bytes());
        let rollover_idx = self
            .state
            .lock()
            .ok()
            .map(|s| s.rollover_count.saturating_add(1))
            .unwrap_or(1);
        let _ = ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                ctx.agent_id.clone(),
                qioqio_core::ExecutorKind::Acp {
                    adapter: "acp-outer-loop".to_owned(),
                },
                EventPayload::CompactionCheckpoint {
                    summary: summary.clone(),
                    pruned_up_to,
                    pinned_constraints_hash: pinned_hash,
                    kept_messages: Vec::new(),
                    request_id: Some(format!("acp-rollover-{rollover_idx}-ev{compacted_events}")),
                },
            ))
            .await;

        let _ = self.context_hygiene.as_ref(); // reference kept for config/anchor alignment

        format!(
            "[QioQio M05 Context Rollover #{rollover_idx} — Fresh Session Handoff]\n\
             Reason: {reason}\n\n\
             Original Task Goal:\n{base_prompt}\n\n\
             Compacted Working State & Inspected Files Ledger:\n{summary}\n\n\
             Continue directly from this verified working state without re-reading unchanged files from scratch."
        )
    }

    /// Evaluates M17's Active SLAM stop gate when an external ACP agent concludes a turn
    /// cleanly, returning retry feedback when verified goals remain unsatisfied and
    /// high-priority frontier entries are still open.
    pub(crate) async fn evaluate_on_stop(
        &self,
        ctx: &ExecutionContext,
        outcome: &AgentRunOutcome,
        stop_retry_count: usize,
        max_stop_retries: usize,
    ) -> Option<String> {
        let m17 = self.radix_control.as_ref()?;
        let pctx = Self::build_plugin_context(ctx);
        let stop_ctx = StopContext {
            stop_retry_count,
            max_stop_retries,
            last_response: (!outcome.final_output.trim().is_empty())
                .then(|| outcome.final_output.clone()),
            last_head_event_id: outcome.head_event_id.clone(),
            work_dir: ctx.work_dir.clone(),
            diagnostics: Vec::new(),
        };
        match m17.on_stop(&pctx, &stop_ctx).await {
            Ok(HookDecision::Retry { feedback }) if !feedback.trim().is_empty() => Some(feedback),
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(error = %err, "ACP outer-loop M17 on_stop hook failed");
                None
            }
        }
    }

    /// Runs `after_agent` hooks on M17 (final asset sync & persistence) and M15 (triggers
    /// `SemanticSieve` fact distillation from ACP events in `events.jsonl`).
    pub(crate) async fn finalize_run(
        &self,
        ctx: &ExecutionContext,
        outcome: &mut AgentRunOutcome,
    ) {
        let pctx = Self::build_plugin_context(ctx);
        if let Some(m17) = &self.radix_control
            && let Err(err) = m17.after_agent(&pctx, outcome).await
        {
            tracing::warn!(error = %err, "ACP outer-loop M17 after_agent failed");
        }
        if let Some(m16) = &self.asset_space
            && let Err(err) = m16.after_agent(&pctx, outcome).await
        {
            tracing::warn!(error = %err, "ACP outer-loop M16 after_agent failed");
        }
        if let Some(m15) = &self.fact_cloud
            && let Err(err) = m15.after_agent(&pctx, outcome).await
        {
            tracing::warn!(error = %err, "ACP outer-loop M15 after_agent failed");
        }
    }
}

#[async_trait]
impl AcpEventObserver for AcpOuterLoopBridge {
    async fn on_event(&self, event: AcpObservedEvent) -> AcpSupervisorAction {
        match event {
            AcpObservedEvent::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => {
                if let Ok(mut st) = self.state.lock() {
                    let norm = normalize_acp_tool_name(&tool_name);
                    st.in_flight_calls.insert(call_id, (norm, arguments));
                    st.thought_chars_in_burst = 0;
                    st.thought_burst_started = None;
                }
                AcpSupervisorAction::Continue
            }
            AcpObservedEvent::MessageChunk { .. } => {
                if let Ok(mut st) = self.state.lock() {
                    st.thought_chars_in_burst = 0;
                    st.thought_burst_started = None;
                }
                AcpSupervisorAction::Continue
            }
            AcpObservedEvent::ThoughtChunk { text } => {
                let maybe_trigger = {
                    let Ok(mut st) = self.state.lock() else {
                        return AcpSupervisorAction::Continue;
                    };
                    if st.pending_action.is_some()
                        || st.intervention_count >= self.config.max_interventions
                    {
                        return AcpSupervisorAction::Continue;
                    }
                    let started = *st.thought_burst_started.get_or_insert_with(Instant::now);
                    st.thought_chars_in_burst =
                        st.thought_chars_in_burst.saturating_add(text.chars().count());
                    let chars_exceeded = self.config.thought_max_chars > 0
                        && st.thought_chars_in_burst >= self.config.thought_max_chars;
                    let secs_exceeded = self.config.thought_max_secs > 0
                        && started.elapsed() >= Duration::from_secs(self.config.thought_max_secs);
                    if chars_exceeded || secs_exceeded {
                        let reason = if chars_exceeded {
                            format!(
                                "acp_thought_guard: reasoning burst reached {} chars (limit {}) without tool execution",
                                st.thought_chars_in_burst, self.config.thought_max_chars
                            )
                        } else {
                            format!(
                                "acp_thought_guard: reasoning burst reached {}s (limit {}s) without tool execution",
                                started.elapsed().as_secs(),
                                self.config.thought_max_secs
                            )
                        };
                        let action = AcpSupervisorAction::CancelForSteering {
                            reason: reason.clone(),
                            prompt: format!(
                                "[QioQio ThoughtGuard Interruption]\n{reason}.\n\
                                 Stop prolonged internal simulation now. Immediately execute one small, concrete tool call or verification command to test your leading hypothesis, or emit your concise final answer if work is complete."
                            ),
                        };
                        st.intervention_count = st.intervention_count.saturating_add(1);
                        st.pending_action = Some(action.clone());
                        Some(action)
                    } else {
                        None
                    }
                };
                maybe_trigger.unwrap_or(AcpSupervisorAction::Continue)
            }
            AcpObservedEvent::ToolResult {
                call_id,
                tool_name,
                output,
                ..
            } => {
                let (ctx_opt, user_goal, call_spec, steer_blocked) = {
                    let Ok(mut st) = self.state.lock() else {
                        return AcpSupervisorAction::Continue;
                    };
                    st.tool_steps_since_rollover = st.tool_steps_since_rollover.saturating_add(1);
                    st.tool_steps_since_steer = st.tool_steps_since_steer.saturating_add(1);
                    st.thought_chars_in_burst = 0;
                    st.thought_burst_started = None;
                    let (norm_name, arguments) = st
                        .in_flight_calls
                        .remove(&call_id)
                        .unwrap_or_else(|| (normalize_acp_tool_name(&tool_name), json!({})));
                    let spec = ToolCallSpec {
                        call_id: ToolCallId::from_string(call_id),
                        name: norm_name,
                        arguments,
                        opaque_state: None,
                    };
                    let cooldown_active = st.last_steer_at.is_some_and(|last| {
                        (self.config.steer_cooldown_secs > 0
                            && last.elapsed() < Duration::from_secs(self.config.steer_cooldown_secs))
                            || st.tool_steps_since_steer < self.config.steer_min_tool_steps
                    });
                    let blocked = st.pending_action.is_some()
                        || st.intervention_count >= self.config.max_interventions
                        || cooldown_active;
                    (st.runtime_ctx.clone(), st.user_goal.clone(), spec, blocked)
                };

                if let (Some(m17), Some(exec_ctx)) = (&self.radix_control, ctx_opt.as_ref()) {
                    let pctx = Self::build_plugin_context(exec_ctx);
                    let tctx = Self::build_tool_context(exec_ctx);
                    m17.observe_external_tool(&pctx, &tctx, &call_spec, &output)
                        .await;
                    let min_stag = (self.config.steer_min_stagnation_steps > 0)
                        .then_some(self.config.steer_min_stagnation_steps);
                    if !steer_blocked
                        && let Ok(Some(directive)) = m17
                            .evaluate_external_steering_typed(&pctx, &user_goal, min_stag)
                            .await
                        && should_hard_cancel_for_directive(directive.kind)
                    {
                        let action = AcpSupervisorAction::CancelForSteering {
                            reason: summarize_steering_reason(&directive.message),
                            prompt: format!(
                                "[QioQio M17 Radix Steering]\n{}\n\n\
                                 Act on this guidance now.",
                                directive.message
                            ),
                        };
                        if let Ok(mut st) = self.state.lock()
                            && st.pending_action.is_none()
                        {
                            st.intervention_count = st.intervention_count.saturating_add(1);
                            st.last_steer_at = Some(Instant::now());
                            st.tool_steps_since_steer = 0;
                            st.pending_action = Some(action.clone());
                            return action;
                        }
                    }
                }
                AcpSupervisorAction::Continue
            }
            AcpObservedEvent::Usage {
                used,
                is_provider_usage,
                ..
            } => {
                if self.config.compaction_max_tokens == 0 || used == 0 {
                    return AcpSupervisorAction::Continue;
                }
                let Ok(mut st) = self.state.lock() else {
                    return AcpSupervisorAction::Continue;
                };
                if is_provider_usage {
                    st.saw_provider_usage = true;
                    st.last_context_used = used;
                } else if !st.saw_provider_usage {
                    st.last_context_used = used;
                }
                if st.pending_action.is_some()
                    || st.intervention_count >= self.config.max_interventions
                    || st.tool_steps_since_rollover < self.config.rollover_min_tool_steps
                {
                    return AcpSupervisorAction::Continue;
                }
                let effective_used = st.last_context_used as usize;
                if effective_used >= self.config.compaction_max_tokens {
                    let reason = format!(
                        "m05_context_rollover: context_used={effective_used} >= compaction_max_tokens={}",
                        self.config.compaction_max_tokens
                    );
                    let action = AcpSupervisorAction::CancelForRollover { reason };
                    st.intervention_count = st.intervention_count.saturating_add(1);
                    st.pending_action = Some(action.clone());
                    return action;
                }
                AcpSupervisorAction::Continue
            }
        }
    }
}

/// Reconstructs normalized `ChatMessage` history from ACP events in `events.jsonl` so M05's
/// `build_compaction_digest_full` produces the exact same inspected-files ledger and tool summary.
fn reconstruct_messages_from_events(events: &[EventEnvelope]) -> Vec<ChatMessage> {
    let mut msgs = Vec::new();
    let mut pending_calls: Vec<ToolCallSpec> = Vec::new();
    let mut text_buf = String::new();

    let flush_assistant = |msgs: &mut Vec<ChatMessage>,
                           text_buf: &mut String,
                           pending_calls: &mut Vec<ToolCallSpec>| {
        if !text_buf.is_empty() || !pending_calls.is_empty() {
            msgs.push(ChatMessage::assistant_tool_calls(
                std::mem::take(text_buf),
                std::mem::take(pending_calls),
            ));
        }
    };

    for ev in events {
        match &ev.payload {
            EventPayload::UserInput { content, .. } => {
                flush_assistant(&mut msgs, &mut text_buf, &mut pending_calls);
                msgs.push(ChatMessage::user(content.clone()));
            }
            EventPayload::ToolCall {
                call_id,
                tool_name,
                arguments,
            } => {
                pending_calls.push(ToolCallSpec {
                    call_id: call_id.clone(),
                    name: normalize_acp_tool_name(tool_name),
                    arguments: arguments.clone(),
                    opaque_state: None,
                });
            }
            EventPayload::ToolResult {
                call_id,
                tool_name,
                output,
                ..
            } => {
                flush_assistant(&mut msgs, &mut text_buf, &mut pending_calls);
                msgs.push(ChatMessage::tool_result(
                    call_id.clone(),
                    normalize_acp_tool_name(tool_name),
                    output.content.clone(),
                ));
            }
            EventPayload::ExternalAgentOutput {
                stream, content, ..
            } if stream == "stdout" => {
                text_buf.push_str(content);
            }
            _ => {}
        }
    }
    flush_assistant(&mut msgs, &mut text_buf, &mut pending_calls);
    msgs
}

/// Helper to build an [`AcpOuterLoopBridge`] from `AssembledPlugins` & profile settings.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_acp_outer_loop_bridge(
    profile: &ProfileConfig,
    progressive_skills: Option<Arc<ProgressiveSkillsPlugin>>,
    context_hygiene: Option<Arc<ContextHygienePlugin>>,
    fact_cloud: Option<Arc<FactCloudPlugin>>,
    asset_space: Option<Arc<AssetSpacePlugin>>,
    radix_control: Option<Arc<RadixControlPlugin>>,
    thought_max_chars: usize,
    thought_max_secs: u64,
) -> Arc<AcpOuterLoopBridge> {
    let cfg = AcpOuterLoopConfig::from_profile(profile, thought_max_chars, thought_max_secs);
    AcpOuterLoopBridge::new(
        cfg,
        progressive_skills,
        context_hygiene,
        fact_cloud,
        asset_space,
        radix_control,
    )
}

#[cfg(test)]
#[path = "acp_harness_bridge_tests.rs"]
mod tests;
