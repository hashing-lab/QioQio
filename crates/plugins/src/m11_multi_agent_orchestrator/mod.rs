pub mod comm;
pub mod comm_acp;
pub mod comm_tools;
pub mod delegate;
pub mod effort_policy;
pub mod frontier_pump;
pub mod frontier_pump_commit;
pub mod frontier_pump_gear;
pub mod frontier_pump_slice;
pub mod pacing_copy;
pub mod reasoning_imprint;
pub mod reasoning_pacing;
pub mod roster_ctf;
pub mod rosters;
pub mod runtime;
pub mod slice_layout;
pub mod slice_projection;
pub mod steering;
pub mod step_activity;
pub mod tools;
pub mod types;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_batch2;
#[cfg(test)]
mod tests_m1a;
#[cfg(test)]
mod tests_nested_subagents;
#[cfg(test)]
mod tests_room_dispatch;

use std::collections::BTreeSet;
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentExecutor, AgentRunOutcome, BlackboardQuery, BlackboardStore, ChatMessage, CoreError,
    CoreResult, Durability, ExecutionContext, HarnessPlugin, HookDecision, InMemoryBlackboardStore,
    ModelHookContext, PluginContext, PluginMetadata, SessionState, Tool, ToolCallNext,
    ToolCallSpec, ToolContext, ToolOutput,
};
use qioqio_core::BlackboardLayer;
use qioqio_llm::RateLimitTracker;
use qioqio_tools::{SpawnSubagentTool, SubagentDelegate};
use tokio::sync::Mutex as AsyncMutex;

pub use comm::{
    ACP_TO_LEADER_MARKER, AcpSubagentSessionBridge, LiveSubagentTransport,
    MAX_ACTIVE_BRANCHES_PER_GROUP, SUBAGENT_EVENT_RING_CAPACITY, SteerDeliveryResult,
    SubagentCommHub, SubagentEventSlice, SubagentLifecycleEvent, SubagentLifecycleEventKind,
    SubagentMessage, SubagentMessageKind, SubagentSnapshot, SubagentStatus, WaitSubagentResult,
    parse_acp_to_leader_line,
};
pub use qioqio_tools::subagent::ModelTier;
pub use delegate::OrchestratorSubagentDelegate;
pub use frontier_pump_gear::{
    ActiveLlmCallGuard, BreakthroughContinuationEvent, DEFAULT_BREAKTHROUGH_EXTENSION_SECS,
    DEFAULT_BREAKTHROUGH_EXTENSION_STEPS, DEFAULT_DEADLOCK_SAFETY_CAP_SECS,
    DEFAULT_FOCUS_MAX_STEPS, DEFAULT_FOCUS_WALL_SECS, DEFAULT_STAGNATION_STEP_LIMIT,
    DEFAULT_TOOL_EXEC_TIMEOUT_SECS, FocusEscalationConfig, FrontierInferenceProfiles,
    InferenceProfile, InferenceRole, SliceBudgetSnapshot, SlotGear, SlotGearController,
    StepBudgetDecision, wait_for_safe_probe_deadline,
};
pub use step_activity::{
    DEFAULT_ACTIVITY_WINDOW_SIZE, DEFAULT_COMPETITIVE_YIELD_STEPS, DEFAULT_FOCUS_MIN_GRACE_STEPS,
    DEFAULT_HARD_LOOP_STALL_LIMIT, DEFAULT_UNCONTESTED_FOCUS_MAX_STEPS,
    DEFAULT_UNCONTESTED_FOCUS_WALL_SECS, QueueCompetitionMode, StepActivityKind,
    StepActivityMonitor, StepActivitySnapshot, ToolStepObservation, canonical_args_digest,
};
pub use effort_policy::{
    EffortPolicyConfig, RoleEffortPolicy, WorkerEffortController, WorkerEffortDecision,
    resolve_synthesizer_decision, role_to_guard_tier,
};
pub use frontier_pump_slice::{
    ProbeExpectedJson, ProbeRuntimeGuardPlugin, compute_soft_wrap_after_secs,
};
pub use reasoning_imprint::{
    DEFAULT_IMPRINT_DECAY_TURNS, ReasoningImprintTracker, apply_probe_runtime_options,
    format_slice_budget_clock_with_think,
};
pub use reasoning_pacing::{
    CampaignPacingBoard, PacingLevel, ReasoningPacingConfig, WatermarkUnit,
};
pub use steering::{
    DEFAULT_MAX_STEERS_PER_SLOT, DEFAULT_STEER_COOLDOWN_SECS, FocusSteeringGuard,
    FocusSteeringRegistry, SteeringReason,
};

/// Builds a `CompileExec`-scoped plugin for cold exploration probes (such as Wave 0 seed probes)
/// so they execute direct tools without recursively invoking `spawn_subagent`.
pub fn build_cold_probe_scope_plugin() -> Arc<dyn HarnessPlugin> {
    Arc::new(delegate::SubagentScopePlugin::new(
        qioqio_tools::SubagentStrategy::CompileExec,
    ))
}
pub use frontier_pump::{
    DEFAULT_EVIDENCE_CLIP_CHARS, DEFAULT_FRONTIER_PROBE_MAX_STEPS,
    DEFAULT_FRONTIER_PROBE_TIMEOUT_SECS, DEFAULT_FRONTIER_PUMP_CONCURRENCY,
    DEFAULT_MAX_PROBE_SLICE_BYTES, DEFAULT_PROBE_EXTENSION_STEPS,
    DEFAULT_PROBE_EXTENSION_TIMEOUT_SECS, DEFAULT_PROBE_MAX_EXTENSIONS, FrontierPump,
    FrontierPumpConfig, FrontierWaveOptions, FrontierWaveResult, IsolatedWorkerDir,
    ProbeArtifactInput, ProbeExtensionState, ProbeFactInput, ProbeInvariantInput,
    ProbeLiveSinkHook, ProbeProgressTracker, ProbeSliceOutcome, ProbeVerdict, PumpFrontierWaveTool,
    SHARED_WORKSPACE_ENV_VAR, SliceProjectionConfig, SliceProjectionInput, parse_probe_verdict,
    render_probe_slice_prompt, render_probe_slice_prompt_for_phase,
    render_probe_slice_prompt_with_invariants, render_probe_slice_structured,
    render_probe_slice_structured_bundled, render_probe_slice_structured_with_brief,
    render_probe_slice_structured_with_context, render_probe_slice_structured_with_overlays,
    render_probe_slice_structured_with_workspace, resolve_shared_workspace_dir,
};
pub use slice_layout::{
    ACTION_CONTRACT_SECTION_HEADER, DEFAULT_PRIOR_INVOCATION_CONCLUSION_CHARS,
    EXECUTION_DISCIPLINE_COPY, FOCUS_SECTION_HEADER, MISSION_CONTEXT_SPILL_FILENAME,
    REFERENCE_SECTION_HEADER,
};
pub use comm_tools::new_manage_room_member_memory_tool;
pub use types::{
    AcpSubagentDelegate, CapabilityFilterSnapshot, CtfCandidateDeliverable, CtfDeliverableVerifier,
    CtfVerificationOutcome, DEFAULT_MAX_ACTIVE_BRANCHES_PER_GROUP, DEFAULT_MAX_FRONTIER_SLOTS,
    MultiAgentOrchestratorConfig, NativeSubagentRuntime, OrchestrationRequest, OrchestrationResult,
    OrchestrationTopology, OrchestratorRuntimeOptions, PLUGIN_ID, RoomMemberDispatcher,
    RoomMemberMemoryAction, RoomMemberMemoryEntryPreview, RoomMemberMemoryOutcome,
    RoomMemberMemoryRequest, RosterExecutionRequest, RosterExecutionResult, SliceLayoutConfig,
    SubagentMuxTemplate, SubtaskSpec, TeamRosterPreset, WorkerOutcomeRecord,
    anonymize_debate_positions, anonymize_text,
};

use types::RoomDispatcherSlot;
use comm_tools::{SteerSubagentTool, WaitSubagentTool};
use delegate::ConcurrencyGate;
use rosters::run_roster_preset;
use runtime::{RuntimeExecutor, select_executor_for, select_topology_for};
use tools::{ListAvailableExecutorsTool, OrchestrateTeamTool};

pub struct MultiAgentOrchestratorPlugin {
    meta: PluginMetadata,
    config: MultiAgentOrchestratorConfig,
    executor_registry: Arc<qioqio_core::ExecutorRegistry>,
    fallback_blackboard: Arc<dyn BlackboardStore>,
    event_emit_lock: Arc<AsyncMutex<()>>,
    runtime_options: OrchestratorRuntimeOptions,
    comm_hub: Arc<SubagentCommHub>,
    room_dispatcher_slot: RoomDispatcherSlot,
}

impl MultiAgentOrchestratorPlugin {
    pub fn new(
        config: MultiAgentOrchestratorConfig,
        executor_registry: Arc<qioqio_core::ExecutorRegistry>,
        fallback_blackboard: Option<Arc<dyn BlackboardStore>>,
    ) -> Self {
        let comm_hub = Arc::new(SubagentCommHub::new(
            config.subagent_to_leader_messaging,
            config.leader_to_subagent_steering,
            None,
        ));
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "multi_agent_orchestrator".to_owned(),
                version: "0.3.0".to_owned(),
                durability: Durability::Capability,
                description: "Adaptive topology orchestrator, context-isolated spawn_subagent runtime, bidirectional subagent communication (native live + ACP hard steering), 429 serialization, and team rosters.".to_owned(),
            },
            config,
            executor_registry,
            fallback_blackboard: fallback_blackboard
                .unwrap_or_else(|| Arc::new(InMemoryBlackboardStore::new())),
            event_emit_lock: Arc::new(AsyncMutex::new(())),
            runtime_options: OrchestratorRuntimeOptions::default(),
            comm_hub,
            room_dispatcher_slot: Arc::new(StdRwLock::new(None)),
        }
    }

    pub fn with_runtime_options(mut self, options: OrchestratorRuntimeOptions) -> Self {
        self.comm_hub
            .set_parent_session(options.parent_session.clone());
        if let Ok(mut guard) = self.room_dispatcher_slot.write() {
            *guard = options.room_dispatcher.clone();
        }
        self.runtime_options = options;
        self
    }

    pub fn with_room_dispatcher(mut self, dispatcher: Arc<dyn RoomMemberDispatcher>) -> Self {
        if let Ok(mut guard) = self.room_dispatcher_slot.write() {
            *guard = Some(Arc::clone(&dispatcher));
        }
        self.runtime_options.room_dispatcher = Some(dispatcher);
        self
    }

    /// Dynamically binds or clears the room dispatcher on an already-mounted Lead plugin.
    pub fn set_room_dispatcher(&self, dispatcher: Option<Arc<dyn RoomMemberDispatcher>>) {
        if let Ok(mut guard) = self.room_dispatcher_slot.write() {
            *guard = dispatcher;
        }
    }

    fn current_room_dispatcher(&self) -> Option<Arc<dyn RoomMemberDispatcher>> {
        self.room_dispatcher_slot
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.runtime_options.room_dispatcher.clone())
    }

    pub fn with_rate_limit_tracker(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.runtime_options.rate_limit_tracker = tracker;
        self
    }

    pub fn with_native_runtime(mut self, runtime: NativeSubagentRuntime) -> Self {
        self.runtime_options.native_runtime = Some(runtime);
        self
    }

    pub fn with_acp_delegate(mut self, delegate: Arc<dyn AcpSubagentDelegate>) -> Self {
        self.runtime_options.acp_delegate = Some(delegate);
        self
    }

    pub fn with_devils_advocate(
        mut self,
        verifier: Arc<dyn crate::m08_clean_critic::DevilsAdvocateVerifier>,
    ) -> Self {
        self.runtime_options.devils_advocate = Some(verifier);
        self
    }

    pub fn with_spawn_subagent_tool(mut self, expose: bool) -> Self {
        self.runtime_options.expose_spawn_subagent_tool = expose;
        self
    }

    pub fn with_parent_session(mut self, session: Arc<dyn SessionState>) -> Self {
        self.comm_hub.set_parent_session(Some(Arc::clone(&session)));
        self.runtime_options.parent_session = Some(session);
        self
    }

    pub fn comm_hub(&self) -> Arc<SubagentCommHub> {
        Arc::clone(&self.comm_hub)
    }

    pub fn with_frontier_pump(mut self, config: FrontierPumpConfig) -> Self {
        self.runtime_options.enable_frontier_pump = true;
        self.runtime_options.frontier_pump_config = config;
        self
    }

    pub fn build_frontier_pump(&self) -> FrontierPump {
        FrontierPump::new(
            self.config.clone(),
            self.runtime_options.frontier_pump_config.clone(),
            Arc::clone(&self.executor_registry),
            self.runtime_options.clone(),
        )
    }

    pub async fn pump_frontier_wave(
        &self,
        blackboard: Arc<dyn BlackboardStore>,
        session_id: &qioqio_core::SessionId,
        tool_ctx: &ToolContext,
        concurrency: Option<usize>,
        max_steps_per_probe: Option<usize>,
        iron_rules: &[String],
    ) -> CoreResult<FrontierWaveResult> {
        self.build_frontier_pump()
            .pump_wave(
                blackboard,
                session_id,
                tool_ctx,
                concurrency,
                max_steps_per_probe,
                iron_rules,
            )
            .await
    }

    pub fn config(&self) -> &MultiAgentOrchestratorConfig {
        &self.config
    }

    pub fn runtime_options(&self) -> &OrchestratorRuntimeOptions {
        &self.runtime_options
    }

    pub fn rate_limit_tracker(&self) -> Arc<RateLimitTracker> {
        Arc::clone(&self.runtime_options.rate_limit_tracker)
    }

    pub fn subagent_delegate(&self) -> Arc<dyn SubagentDelegate> {
        Arc::new(self.build_delegate())
    }

    fn build_delegate(&self) -> OrchestratorSubagentDelegate {
        OrchestratorSubagentDelegate::new(
            self.config.clone(),
            Arc::clone(&self.executor_registry),
            Arc::clone(&self.fallback_blackboard),
            self.runtime_options.clone(),
        )
        .with_comm_hub(Arc::clone(&self.comm_hub))
        .with_room_dispatcher_slot(Arc::clone(&self.room_dispatcher_slot))
    }

    fn build_gate(&self) -> ConcurrencyGate {
        ConcurrencyGate::new(
            Arc::clone(&self.runtime_options.rate_limit_tracker),
            self.runtime_options.rate_limit_serialize_threshold,
            self.runtime_options.max_concurrent_workers,
        )
    }

    pub fn select_topology(&self, req: &OrchestrationRequest) -> OrchestrationTopology {
        select_topology_for(&self.executor_registry, req)
    }

    pub fn select_executor(
        &self,
        spec: &SubtaskSpec,
        exclude_ids: &BTreeSet<String>,
    ) -> Option<Arc<dyn AgentExecutor>> {
        select_executor_for(&self.executor_registry, spec, exclude_ids)
    }

    pub async fn orchestrate(
        &self,
        req: OrchestrationRequest,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<OrchestrationResult> {
        let gate = self.build_gate();
        let rt = RuntimeExecutor {
            config: &self.config,
            executor_registry: &self.executor_registry,
            event_emit_lock: &self.event_emit_lock,
            gate: &gate,
        };
        rt.orchestrate(req, base_ctx).await
    }

    pub async fn run_roster(
        &self,
        req: RosterExecutionRequest,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<RosterExecutionResult> {
        let delegate = self.build_delegate();
        run_roster_preset(
            &self.config,
            &self.executor_registry,
            &self.runtime_options,
            &delegate,
            req,
            base_ctx,
        )
        .await
    }
}

#[async_trait]
impl HarnessPlugin for MultiAgentOrchestratorPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut list: Vec<Arc<dyn Tool>> = vec![
            Arc::new(OrchestrateTeamTool {
                config: self.config.clone(),
                executor_registry: Arc::clone(&self.executor_registry),
                fallback_blackboard: Arc::clone(&self.fallback_blackboard),
                rate_limit_tracker: Arc::clone(&self.runtime_options.rate_limit_tracker),
                rate_limit_threshold: self.runtime_options.rate_limit_serialize_threshold,
                max_concurrent_workers: self.runtime_options.max_concurrent_workers,
            }),
            Arc::new(ListAvailableExecutorsTool {
                executor_registry: Arc::clone(&self.executor_registry),
            }),
        ];
        if self.runtime_options.expose_spawn_subagent_tool {
            let active_room_dispatcher = self.current_room_dispatcher();
            list.push(Arc::new(
                SpawnSubagentTool::new(self.subagent_delegate())
                    .with_caps(
                        self.runtime_options.subagent_max_steps,
                        self.runtime_options.subagent_max_token_budget_pct,
                    )
                    .with_max_wall_secs_cap(self.runtime_options.default_hypothesis_timeout_secs)
                    .with_default_strategy(self.runtime_options.subagent_default_strategy)
                    .with_room_isolation(active_room_dispatcher.is_some())
                    .with_budget_controls(self.runtime_options.expose_subagent_budget_controls),
            ));
            list.push(Arc::new(SteerSubagentTool {
                comm_hub: Arc::clone(&self.comm_hub),
                room_dispatcher: active_room_dispatcher.clone(),
                room_dispatcher_slot: Some(Arc::clone(&self.room_dispatcher_slot)),
            }));
            list.push(Arc::new(WaitSubagentTool {
                comm_hub: Arc::clone(&self.comm_hub),
            }));
            if active_room_dispatcher.is_some() {
                list.push(new_manage_room_member_memory_tool(
                    active_room_dispatcher,
                    Some(Arc::clone(&self.room_dispatcher_slot)),
                ));
            }
        }
        if self.runtime_options.enable_frontier_pump {
            list.push(Arc::new(PumpFrontierWaveTool {
                pump: self.build_frontier_pump(),
                fallback_blackboard: Arc::clone(&self.fallback_blackboard),
            }));
        }
        list
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if !self.comm_hub.is_leader_to_subagent_enabled()
            && let Some(mask) = model_ctx.visible_tool_mask.as_mut()
        {
            mask.remove("steer_subagent");
        }
        let unpushed = self.comm_hub.drain_unpushed_leader_messages();
        if !unpushed.is_empty() {
            let mut lines = vec!["[Incoming Subagent Messages]".to_owned()];
            for m in unpushed {
                lines.push(format!(
                    "- [{} ({}, {})]: {}",
                    m.from_subagent_id,
                    m.role,
                    m.kind.as_str(),
                    m.content
                ));
            }
            model_ctx
                .messages
                .push(ChatMessage::plugin_context(PLUGIN_ID, lines.join("\n")));
        }
        if let Some(disp) = self.current_room_dispatcher() {
            let summary = disp.members_summary();
            let trimmed = summary.trim();
            if !trimmed.is_empty() {
                let block = format!(
                    "<room_members>\n{trimmed}\n\
Writing `@<handle>` in plain text does NOT wake up a room member — always invoke named room members via `spawn_subagent(roster_role=\"<handle>\", background=true, isolation=\"shared\"|\"worktree\", task=...)`.\n\
Wait on completions via `wait_subagent(wait_any=true)` and steer or cancel via `steer_subagent(target=\"<handle>\", ...)`.\n\
Inspect, compact, rewrite, clear, or open a fresh session for a member via `manage_room_member_memory(member=\"<handle>\", action=\"inspect\"|\"compact\"|\"rewrite\"|\"clear\"|\"new_session\", ...)`.\n\
Omit `roster_role` (or use an unnamed role) for private ephemeral subagents.\n\
</room_members>"
                );
                if !model_ctx.messages.iter().any(|m| m.content == block) {
                    model_ctx
                        .messages
                        .push(ChatMessage::plugin_context("m11_room_members", block));
                }
            }
        }
        if !self.config.multi_agent_projection {
            return Ok(HookDecision::Continue);
        }
        let core = ctx
            .blackboard
            .list(BlackboardQuery {
                layer: Some(BlackboardLayer::Core),
                kind: None,
                prefix: None,
                top_k: self.config.projection_top_k,
            })
            .await?;
        let working = ctx
            .blackboard
            .list(BlackboardQuery {
                layer: Some(BlackboardLayer::Working),
                kind: None,
                prefix: None,
                top_k: self.config.projection_top_k,
            })
            .await?;
        if core.is_empty() && working.is_empty() {
            return Ok(HookDecision::Continue);
        }
        let mut lines = vec!["[Multi-Agent Blackboard Context]".to_owned()];
        for e in core.iter().chain(working.iter()) {
            let val_str = serde_json::to_string(&e.value).unwrap_or_else(|_| "null".to_owned());
            let clipped: String = val_str.chars().take(240).collect();
            lines.push(format!("- {}: {}", e.key, clipped));
        }
        let mut rendered = lines.join("\n");
        if rendered.chars().count() > 8_192 {
            rendered = format!("{}\n... [truncated]", rendered.chars().take(8_192).collect::<String>());
        }
        if !model_ctx.messages.iter().any(|m| m.content == rendered) {
            model_ctx.messages.push(ChatMessage::plugin_context(
                "m11_blackboard_projection",
                rendered,
            ));
        }
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if call.name == "pump_frontier_wave" {
            let concurrency = call
                .arguments
                .get("concurrency")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            let max_steps = call
                .arguments
                .get("max_steps_per_probe")
                .and_then(serde_json::Value::as_u64)
                .and_then(|v| usize::try_from(v).ok());
            let pinned = ctx.session.pinned_constraints().await;
            let wave = self
                .pump_frontier_wave(
                    Arc::clone(&ctx.blackboard),
                    &ctx.session_id,
                    tool_ctx,
                    concurrency,
                    max_steps,
                    &pinned,
                )
                .await?;
            return Ok(ToolOutput::ok(serde_json::to_string_pretty(&wave)?));
        }
        if call.name != "orchestrate_team" {
            return next.call(call).await;
        }
        let req: OrchestrationRequest = serde_json::from_value(call.arguments).map_err(|e| {
            CoreError::tool(
                "orchestrate_team",
                format!("invalid OrchestrationRequest arguments: {e}"),
            )
        })?;
        let exec_ctx = ExecutionContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            workspace_root: ctx.workspace_root.clone(),
            work_dir: tool_ctx.work_dir.clone(),
            session: Arc::clone(&ctx.session),
            event_log: Arc::clone(&ctx.event_log),
            blackboard: Arc::clone(&ctx.blackboard),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: tool_ctx.sandbox_handle.clone(),
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: tool_ctx.env.clone(),
            cancel_rx: tool_ctx.cancel.clone(),
        };
        let res = self.orchestrate(req, &exec_ctx).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?))
    }

    async fn after_agent(
        &self,
        ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        let _ = self.comm_hub.cancel_all_running();
        let intents = ctx.blackboard.list_intents().await?;
        for claim in intents {
            if claim.owner == ctx.agent_id {
                let _ = ctx
                    .blackboard
                    .release_intent(&claim.key, &ctx.agent_id)
                    .await;
            }
        }
        Ok(())
    }
}
