use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use qioqio_core::{
    AgentExecutor, AgentId, AgentTask, BudgetLimits, BudgetUsage, CoreError, CoreResult,
    DefaultSessionState, EventEnvelope, EventId, EventLog, EventPayload, ExecutionContext,
    ExecutorKind, ExecutorKindTag, ExecutorRegistry, FollowUpTask, HarnessEngine,
    InMemoryBlackboardStore, InMemoryEventLog, ModelStreamUpdate, PluginManager, RunTermination,
    SessionId, SessionState, SessionStatus, SteeringMessage, TaskId, TokenUsage, ToolContext,
};
use qioqio_tools::subagent::ModelTier;
use qioqio_tools::{
    BashPtyTool, DEFAULT_SUBAGENT_MAX_STEPS, DEFAULT_SUBAGENT_TOKEN_BUDGET_PCT,
    MAX_CONFIGURABLE_SUBAGENT_STEPS, MAX_CONFIGURABLE_SUBAGENT_TOKEN_BUDGET_PCT,
    MuxSessionManager, MuxSessionTool, SpawnSubagentTool, SubagentDelegate, SubagentOutcome,
    SubagentRequest, SubagentStrategy,
};
use tokio::sync::{Mutex as AsyncMutex, Notify, watch};
use tokio::task::JoinHandle;

use crate::m08_clean_critic::CitationVerifier;

use super::super::comm::{LiveSubagentTransport, SubagentCommHub, SubagentStatus};
use super::super::comm_tools::{MessageLeaderTool, SteerSubagentTool, WaitSubagentTool};
use super::super::types::{
    HARD_MAX_CONCURRENT_CHILD_SUBAGENTS, MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions,
    PLUGIN_ID, RoomDispatcherSlot, RoomMemberDispatcher,
};
use super::gate::ConcurrencyGate;
use super::resume::{
    open_subagent_persistent_log, update_subagent_meta_status, validate_resume_subagent_id,
};
use super::scope::SubagentScopePlugin;

pub(super) struct CancelBridgeGuard(Option<JoinHandle<()>>);

impl Drop for CancelBridgeGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

pub(super) fn spawn_cancel_bridge(
    parent: Option<watch::Receiver<bool>>,
    child_tx: watch::Sender<bool>,
) -> CancelBridgeGuard {
    let handle = parent.map(|mut rx| {
        tokio::spawn(async move {
            if *rx.borrow() {
                let _ = child_tx.send(true);
                return;
            }
            while rx.changed().await.is_ok() {
                if *rx.borrow() {
                    let _ = child_tx.send(true);
                    break;
                }
            }
        })
    });
    CancelBridgeGuard(handle)
}

struct SubagentFinishGuard {
    comm_hub: Arc<SubagentCommHub>,
    subagent_id: String,
    settled: bool,
}

impl SubagentFinishGuard {
    fn new(comm_hub: Arc<SubagentCommHub>, subagent_id: String) -> Self {
        Self {
            comm_hub,
            subagent_id,
            settled: false,
        }
    }

    fn settle(&mut self, status: SubagentStatus, outcome: Option<SubagentOutcome>) {
        self.settled = true;
        self.comm_hub.finish(&self.subagent_id, status, outcome);
    }
}

impl Drop for SubagentFinishGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.comm_hub
                .finish(&self.subagent_id, SubagentStatus::Aborted, None);
        }
    }
}

/// Ensures every running child subagent spawned by a depth-1 worker is cancelled immediately
/// whenever the parent worker exits (completion, timeout, cancellation, or error).
struct ChildSubtreeCancelGuard {
    parent_cancel_tx: watch::Sender<bool>,
    child_comm_hub: Arc<SubagentCommHub>,
}

impl Drop for ChildSubtreeCancelGuard {
    fn drop(&mut self) {
        let _ = self.parent_cancel_tx.send(true);
        let _ = self.child_comm_hub.cancel_all_running();
    }
}

fn is_protected_nested_env_key(key: &str, extra_prefixes: &[String]) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    if upper.starts_with("QIOQIO_") {
        return true;
    }
    extra_prefixes
        .iter()
        .any(|prefix| !prefix.is_empty() && upper.starts_with(prefix.as_str()))
}

/// Ensures `StaticSkillCommandGuardPlugin` removes per-subagent session state even when a
/// subagent is cancelled or times out (where `HarnessEngine::after_agent` does not run).
struct StaticGuardSessionCleanupGuard {
    guard: Option<Arc<crate::m02_progressive_skills::StaticSkillCommandGuardPlugin>>,
    session_id: SessionId,
}

impl Drop for StaticGuardSessionCleanupGuard {
    fn drop(&mut self) {
        if let Some(ref guard) = self.guard {
            guard.clear_session(&self.session_id);
        }
    }
}

/// Wraps a subagent's `DefaultSessionState` to:
/// 1. Forward `record_usage(...)` up to the parent session so nested child token spend is
///    accounted against parent/root budgets;
/// 2. Track & signal unread preemptive leader steering directives (excluding non-preemptive
///    child `subagent:*->leader` inbox pushes) so a depth-1 worker sleeping inside `wait_subagent`
///    wakes instantaneously without false wakeups or lost-wakeup races.
struct BudgetForwardingSessionState {
    inner: DefaultSessionState,
    parent_session: Option<Arc<dyn SessionState>>,
    steer_signal: Option<(Arc<Notify>, Arc<AtomicUsize>)>,
    /// Serializes `push_steering`, `drain_steering`, and `rollback_to` against `steer_signal`'s
    /// atomic pending counter so a concurrent push/drain cannot leave a sticky `pending >= 1`.
    /// Never acquired by `WaitSubagentTool`.
    steer_lock: AsyncMutex<()>,
}

#[async_trait]
impl SessionState for BudgetForwardingSessionState {
    fn session_id(&self) -> &SessionId {
        self.inner.session_id()
    }

    fn event_log(&self) -> Arc<dyn EventLog> {
        self.inner.event_log()
    }

    fn observe_model_stream(&self, request_id: &EventId, update: ModelStreamUpdate) {
        self.inner.observe_model_stream(request_id, update);
    }

    async fn status(&self) -> SessionStatus {
        self.inner.status().await
    }

    async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
        self.inner.set_status(status).await
    }

    async fn head_event(&self) -> CoreResult<Option<EventId>> {
        self.inner.head_event().await
    }

    async fn append_event(&self, event: EventEnvelope) -> CoreResult<EventId> {
        self.inner.append_event(event).await
    }

    async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
        let _guard = self.steer_lock.lock().await;
        let res = self.inner.rollback_to(event_id).await;
        if res.is_ok()
            && let Some((_, ref pending)) = self.steer_signal
        {
            pending.store(0, Ordering::Release);
        }
        res
    }

    async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
        self.inner.enqueue_followup(task).await
    }

    async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
        self.inner.pop_followup().await
    }

    async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
        let should_wake_waiter = msg.preempt && !msg.source.starts_with("subagent:");
        let _guard = self.steer_lock.lock().await;
        let res = self.inner.push_steering(msg).await;
        if res.is_ok()
            && should_wake_waiter
            && let Some((ref notify, ref pending)) = self.steer_signal
        {
            pending.fetch_add(1, Ordering::Release);
            notify.notify_waiters();
        }
        res
    }

    async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
        let _guard = self.steer_lock.lock().await;
        let res = self.inner.drain_steering().await;
        if res.is_ok()
            && let Some((_, ref pending)) = self.steer_signal
        {
            // DefaultSessionState::drain_steering always drains the entire steering queue.
            pending.store(0, Ordering::Release);
        }
        res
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
        self.inner.record_usage(usage).await?;
        if let Some(ref parent) = self.parent_session {
            let _ = parent.record_usage(usage).await;
        }
        Ok(())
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

#[derive(Clone)]
pub struct OrchestratorSubagentDelegate {
    pub(super) config: MultiAgentOrchestratorConfig,
    pub(super) executor_registry: Arc<ExecutorRegistry>,
    pub(super) fallback_blackboard: Arc<dyn qioqio_core::BlackboardStore>,
    pub(super) options: OrchestratorRuntimeOptions,
    pub(super) gate: ConcurrencyGate,
    pub(super) comm_hub: Arc<SubagentCommHub>,
    pub(super) room_dispatcher_slot: RoomDispatcherSlot,
    pub(super) nesting_depth: u8,
    pub(super) parent_deadline: Option<Instant>,
}

impl OrchestratorSubagentDelegate {
    pub fn new(
        config: MultiAgentOrchestratorConfig,
        executor_registry: Arc<ExecutorRegistry>,
        fallback_blackboard: Arc<dyn qioqio_core::BlackboardStore>,
        options: OrchestratorRuntimeOptions,
    ) -> Self {
        let gate = ConcurrencyGate::new(
            Arc::clone(&options.rate_limit_tracker),
            options.rate_limit_serialize_threshold,
            options.max_concurrent_workers,
        )
        .with_frontier_slots(options.max_frontier_slots);
        let comm_hub = Arc::new(SubagentCommHub::new(
            config.subagent_to_leader_messaging,
            config.leader_to_subagent_steering,
            options.parent_session.clone(),
        ));
        let room_dispatcher_slot = Arc::new(RwLock::new(options.room_dispatcher.clone()));
        Self {
            config,
            executor_registry,
            fallback_blackboard,
            options,
            gate,
            comm_hub,
            room_dispatcher_slot,
            nesting_depth: 0,
            parent_deadline: None,
        }
    }

    pub fn with_comm_hub(mut self, comm_hub: Arc<SubagentCommHub>) -> Self {
        self.comm_hub = comm_hub;
        self
    }

    pub(crate) fn with_room_dispatcher_slot(mut self, slot: RoomDispatcherSlot) -> Self {
        self.room_dispatcher_slot = slot;
        self
    }

    fn resolve_room_member(
        &self,
        req: &SubagentRequest,
    ) -> CoreResult<Option<(Arc<dyn RoomMemberDispatcher>, String)>> {
        let Some(raw) = req.roster_role.as_deref().map(str::trim) else {
            return Ok(None);
        };
        let explicit_at = raw.starts_with('@');
        let handle = raw.strip_prefix('@').unwrap_or(raw).trim();
        if handle.is_empty() {
            if explicit_at {
                return Err(CoreError::NotFound(
                    "empty '@' room member handle in roster_role".to_owned(),
                ));
            }
            return Ok(None);
        }
        let Some(dispatcher) = self
            .room_dispatcher_slot
            .read()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| self.options.room_dispatcher.clone())
        else {
            return Ok(None);
        };
        if dispatcher.has_member(handle) {
            return Ok(Some((dispatcher, handle.to_owned())));
        }
        if explicit_at {
            return Err(CoreError::NotFound(format!(
                "room member '@{handle}' is not a dispatchable non-lead member in this room"
            )));
        }
        Ok(None)
    }

    pub fn comm_hub(&self) -> Arc<SubagentCommHub> {
        Arc::clone(&self.comm_hub)
    }

    pub(crate) fn gate(&self) -> &ConcurrencyGate {
        &self.gate
    }

    async fn compute_subagent_budget(&self, req: &SubagentRequest) -> BudgetLimits {
        let max_steps = if self.options.subagent_max_steps == 0 {
            req.max_steps
                .filter(|&s| s > 0)
                .map(|s| usize::try_from(s.min(MAX_CONFIGURABLE_SUBAGENT_STEPS)).unwrap_or(0))
                .unwrap_or(0)
        } else {
            let steps_cap = self
                .options
                .subagent_max_steps
                .clamp(1, MAX_CONFIGURABLE_SUBAGENT_STEPS);
            let default_steps = DEFAULT_SUBAGENT_MAX_STEPS.min(steps_cap);
            usize::try_from(
                req.max_steps
                    .unwrap_or(default_steps)
                    .clamp(1, steps_cap),
            )
            .unwrap_or(12)
        };
        let pct_cap = self
            .options
            .subagent_max_token_budget_pct
            .clamp(1, MAX_CONFIGURABLE_SUBAGENT_TOKEN_BUDGET_PCT);
        let default_pct = DEFAULT_SUBAGENT_TOKEN_BUDGET_PCT.min(pct_cap);
        let pct = req
            .token_budget_pct
            .unwrap_or(default_pct)
            .clamp(1, pct_cap);

        let remaining_pool = if let Some(parent) = &self.options.parent_session {
            let limits = parent.budget_limits().await;
            let usage = parent.budget_usage().await;
            let rem = limits.max_tokens.saturating_sub(usage.total_tokens);
            if limits.max_tokens > 0 {
                rem
            } else {
                self.config.default_budget.max_tokens
            }
        } else {
            self.config.default_budget.max_tokens
        };

        let max_tokens = if let Some(explicit) = req.max_tokens.filter(|&v| v > 0) {
            if remaining_pool > 0 {
                explicit.min(remaining_pool).max(1)
            } else {
                explicit
            }
        } else if remaining_pool == 0 {
            0
        } else {
            let scaled = (u128::from(remaining_pool) * u128::from(pct)) / 100;
            u64::try_from(scaled).unwrap_or(u64::MAX).max(1)
        };
        let mut max_wall_secs = if self.config.default_budget.max_wall_secs == 0 {
            // Parent session has wall-clock timeout disabled (`0 = unlimited`):
            // honor an explicit caller-provided subagent cap if non-zero, otherwise unlimited.
            req.max_wall_secs.filter(|&s| s > 0).unwrap_or(0)
        } else {
            let wall_ceiling = if self.options.default_hypothesis_timeout_secs == 0 {
                self.config.default_budget.max_wall_secs.max(1)
            } else {
                self.options
                    .default_hypothesis_timeout_secs
                    .min(self.config.default_budget.max_wall_secs)
                    .max(1)
            };
            req.max_wall_secs
                .map(|s| s.clamp(1, wall_ceiling))
                .unwrap_or(wall_ceiling)
        };
        if let Some(deadline) = self.parent_deadline {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_secs()
                .max(1);
            max_wall_secs = if max_wall_secs == 0 {
                remaining
            } else {
                max_wall_secs.min(remaining)
            };
        }

        BudgetLimits {
            max_steps,
            max_tokens,
            max_wall_secs,
        }
    }

    pub(super) fn build_scoped_prompt(
        req: &SubagentRequest,
        is_acp: bool,
        allow_message_leader: bool,
    ) -> String {
        Self::build_scoped_prompt_with_nesting(req, is_acp, allow_message_leader, 1, None)
    }

    fn build_scoped_prompt_with_nesting(
        req: &SubagentRequest,
        is_acp: bool,
        allow_message_leader: bool,
        spawned_depth: u8,
        nested_child_cap: Option<usize>,
    ) -> String {
        let mut parts = vec![req.task.clone()];
        if !req.target_files.is_empty() {
            parts.push(format!("Target files: {}", req.target_files.join(", ")));
        }
        if let Some(notes) = &req.context_notes {
            parts.push(format!("Context notes:\n{notes}"));
        }
        if req.strategy == SubagentStrategy::StaticSearch {
            parts.push(
                "Strategy constraint: StaticSearch (READ-ONLY — bash_pty/write/edit/fact_record/asset_write are NOT available; use only read-only file/search/web tools, report findings in your final response or via message_leader, and cite file:line references for all claims)."
                    .to_owned(),
            );
        } else {
            parts.push(format!(
                "Strategy constraint: {:?} (cite file:line references for all claims).",
                req.strategy
            ));
        }
        if let Some(cap) = nested_child_cap {
            parts.push(format!(
                "Bounded child subagents enabled (max {cap} concurrent): you may spawn leaf helpers via spawn_subagent(background=true, ...)/wait_subagent/steer_subagent ONLY for substantive orthogonal branches (>=5 steps expected) with compact <=1KB context_notes; keep persistent background tunnels in this parent session (leaf helpers cannot recurse and auto-cancel when you exit)."
            ));
        } else if spawned_depth >= 2 {
            parts.push(
                "Leaf helper scope: execute directly without spawning nested subagents, NEVER tear down or reset shared environment leases, and return concise verified findings in your final response (or via message_leader)."
                    .to_owned(),
            );
        }
        if allow_message_leader {
            if is_acp {
                parts.push(
                    "Proactive leader messaging is enabled (no MCP): to notify the leader mid-run, output a single line starting with '[[TO_LEADER]] <message>' or '[[TO_LEADER:question|finding|alert]] <message>'."
                        .to_owned(),
                );
            } else {
                parts.push(
                    "Proactive leader messaging is enabled: you may call 'message_leader' to send progress updates, findings, alerts, or questions to the leader while running."
                        .to_owned(),
                );
            }
        }
        parts.join("\n\n")
    }

    fn find_executor_for_target(&self, executor_str: &str) -> Option<Arc<dyn AgentExecutor>> {
        let trimmed = executor_str.trim();
        if trimmed == "native" {
            return self
                .executor_registry
                .list_by_kind(ExecutorKindTag::Native)
                .into_iter()
                .next();
        }
        if let Some(name) = trimmed.strip_prefix("acp:") {
            return self
                .executor_registry
                .list_by_kind(ExecutorKindTag::Acp)
                .into_iter()
                .find(|e| {
                    e.id() == name
                        || e.id() == trimmed
                        || matches!(e.kind(), ExecutorKind::Acp { adapter } if adapter == name)
                });
        }
        if let Some(name) = trimmed.strip_prefix("cli:") {
            return self
                .executor_registry
                .list_by_kind(ExecutorKindTag::GenericCli)
                .into_iter()
                .find(|e| {
                    e.id() == name
                        || e.id() == trimmed
                        || matches!(e.kind(), ExecutorKind::GenericCli { command } if command == name)
                });
        }
        self.executor_registry.get(trimmed)
    }

    async fn run_native_engine(
        &self,
        subagent_id: &str,
        ctx: &ToolContext,
        req: &SubagentRequest,
        sub_budget: BudgetLimits,
        failure_outcome_out: &mut Option<SubagentOutcome>,
    ) -> CoreResult<SubagentOutcome> {
        let Some(rt) = &self.options.native_runtime else {
            return Err(CoreError::plugin(
                PLUGIN_ID,
                "native_runtime not configured and no native AgentExecutor registered",
            ));
        };

        let allow_message_leader = self.comm_hub.is_subagent_to_leader_enabled();
        let role = req
            .roster_role
            .clone()
            .unwrap_or_else(|| "worker".to_owned());

        let requested_tier = req.model_tier.unwrap_or(ModelTier::Default);
        let (effective_tier, frontier_slot_busy, _frontier_permit) =
            if requested_tier == ModelTier::Frontier {
                if rt.tier_llms.contains_key(&ModelTier::Frontier) {
                    match self.gate.try_acquire_frontier_slot() {
                        Some(permit) => (ModelTier::Frontier, false, Some(permit)),
                        None => (ModelTier::Default, true, None),
                    }
                } else {
                    (ModelTier::Default, false, None)
                }
            } else if requested_tier == ModelTier::Default
                || rt.tier_llms.contains_key(&requested_tier)
            {
                (requested_tier, false, None)
            } else {
                (ModelTier::Default, false, None)
            };
        let selected_llm = rt
            .tier_llms
            .get(&effective_tier)
            .map(Arc::clone)
            .unwrap_or_else(|| {
                rt.tier_llms
                    .get(&ModelTier::Default)
                    .map(Arc::clone)
                    .unwrap_or_else(|| Arc::clone(&rt.llm))
            });
        let tier_detail = frontier_slot_busy.then(|| "tier_busy:frontier->default".to_owned());
        self.comm_hub.record_tier_routing(
            subagent_id,
            effective_tier,
            frontier_slot_busy,
            tier_detail,
        );

        struct OpenedSubagentLog {
            log: Arc<dyn EventLog>,
            meta_path: Option<PathBuf>,
            prior_history: Vec<qioqio_core::ChatMessage>,
            persisted_work_dir: Option<PathBuf>,
            persisted_env: BTreeMap<String, String>,
        }
        let OpenedSubagentLog {
            log,
            meta_path,
            prior_history,
            persisted_work_dir,
            persisted_env,
        } = if let Some(ref resume_id) = req.resume_subagent_id {
            if !self.options.sticky_resume_enabled {
                let msg = "sticky resume is disabled in M11 configuration".to_owned();
                if self.nesting_depth >= 1 {
                    return Err(CoreError::tool("spawn_subagent", msg));
                }
                return Err(CoreError::SafetyViolation(msg));
            }
            let Some(logs_dir) = &rt.subagent_logs_dir else {
                return Err(CoreError::InvalidState(
                    "subagent_logs_dir is not configured for sticky resume".to_owned(),
                ));
            };
            let resumed = open_subagent_persistent_log(logs_dir, resume_id, true).await?;
            OpenedSubagentLog {
                log: resumed.log,
                meta_path: Some(resumed.meta_path),
                prior_history: resumed.prior_history,
                persisted_work_dir: resumed.persisted_work_dir,
                persisted_env: resumed.persisted_env,
            }
        } else if let Some(logs_dir) = &rt.subagent_logs_dir {
            let persistent = open_subagent_persistent_log(logs_dir, subagent_id, false).await?;
            OpenedSubagentLog {
                log: persistent.log,
                meta_path: Some(persistent.meta_path),
                prior_history: Vec::new(),
                persisted_work_dir: None,
                persisted_env: BTreeMap::new(),
            }
        } else {
            OpenedSubagentLog {
                log: Arc::new(InMemoryEventLog::new()),
                meta_path: None,
                prior_history: Vec::new(),
                persisted_work_dir: None,
                persisted_env: BTreeMap::new(),
            }
        };

        let spawned_depth = self.nesting_depth.saturating_add(1);
        let allow_nested = spawned_depth < self.options.max_subagent_depth
            && req.strategy == SubagentStrategy::CompileExec
            && !ctx.read_only;
        let nested_child_cap = allow_nested.then(|| {
            self.options
                .max_concurrent_child_subagents
                .clamp(1, HARD_MAX_CONCURRENT_CHILD_SUBAGENTS)
        });
        let parent_steer_signal =
            allow_nested.then(|| (Arc::new(Notify::new()), Arc::new(AtomicUsize::new(0))));

        let session_id = SessionId::new();
        let _static_guard_cleanup = StaticGuardSessionCleanupGuard {
            guard: self.options.static_skill_guard.clone(),
            session_id: session_id.clone(),
        };
        let mut initial_pinned = Vec::new();
        for msg in &prior_history {
            if !matches!(msg.role, qioqio_core::Role::System | qioqio_core::Role::User) {
                continue;
            }
            for line in msg.content.lines().map(str::trim) {
                if line.starts_with("[PINNED]") && !initial_pinned.iter().any(|p| p == line) {
                    initial_pinned.push(line.to_owned());
                }
            }
        }
        let sub_session: Arc<dyn SessionState> = Arc::new(BudgetForwardingSessionState {
            inner: DefaultSessionState::new(
                session_id.clone(),
                Arc::clone(&log),
                sub_budget,
                initial_pinned,
            ),
            parent_session: self.options.parent_session.clone(),
            steer_signal: parent_steer_signal.clone(),
            steer_lock: AsyncMutex::new(()),
        });

        let (sub_cancel_tx, mut sub_cancel_rx) = watch::channel(ctx.is_cancelled());
        let child_cleanup_cancel_tx = sub_cancel_tx.clone();
        let _cancel_bridge = spawn_cancel_bridge(ctx.cancel.clone(), sub_cancel_tx.clone());
        let task_preview: String = req.task.chars().take(120).collect();
        self.comm_hub
            .attach_transport(
                subagent_id.to_owned(),
                role.clone(),
                "native".to_owned(),
                task_preview,
                LiveSubagentTransport::Native {
                    sub_session: Arc::clone(&sub_session),
                    cancel_tx: sub_cancel_tx,
                },
            )
            .await;
        if *sub_cancel_rx.borrow() {
            return Ok(SubagentOutcome {
                summary: "Subagent cancelled before start.".to_owned(),
                evidence_event_ids: Vec::new(),
                file_line_refs: Vec::new(),
                used_steps: 0,
                used_tokens: 0,
                serialized_due_to_429: false,
                aborted: true,
                subagent_id: Some(subagent_id.to_owned()),
                effective_model_tier: Some(effective_tier),
                frontier_slot_busy,
                branch_group_id: req.branch_group_id.clone(),
            });
        }

        let (sub_workspace_root, sub_work_dir) = if req
            .work_dir
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            resolve_subagent_work_dir(ctx, req)?
        } else if let Some(saved_wd) = persisted_work_dir {
            let canon = std::fs::canonicalize(&saved_wd).unwrap_or(saved_wd);
            let canon_ws = std::fs::canonicalize(&ctx.workspace_root)
                .unwrap_or_else(|_| ctx.workspace_root.clone());
            let ws_root = if canon.starts_with(&canon_ws) {
                canon_ws
            } else {
                canon.clone()
            };
            (ws_root, canon)
        } else {
            resolve_subagent_work_dir(ctx, req)?
        };
        if spawned_depth >= 2 {
            let canon_parent_ws = std::fs::canonicalize(&ctx.workspace_root)
                .unwrap_or_else(|_| ctx.workspace_root.clone());
            if !sub_work_dir.starts_with(&canon_parent_ws) {
                return Err(CoreError::tool(
                    "spawn_subagent",
                    format!(
                        "nested subagent work_dir '{}' must stay inside parent workspace '{}'",
                        sub_work_dir.display(),
                        canon_parent_ws.display()
                    ),
                ));
            }
        }
        let mut effective_req_env = persisted_env;
        for (k, v) in &req.env {
            effective_req_env.insert(k.clone(), v.clone());
        }
        if let Some(ref mp) = meta_path {
            super::resume::update_subagent_meta_status_with_env(
                mp,
                subagent_id,
                &role,
                &sub_work_dir,
                "running",
                effective_req_env.clone(),
            );
        }
        let _sub_grants =
            SubagentPathGrantsGuard::inherit_from(&ctx.session_id, &session_id, &sub_work_dir);

        // Mint an isolated per-subagent MuxSessionManager when configured so concurrent
        // subagents never leak `[Background Jobs]`, collide on `mux_session` IDs, or contend on
        // shared `max_background_jobs` quotas. When `preserve_processes_on_exit` is enabled,
        // live external mux sessions (`tmux`/`rmux`) survive exit and are handed off in the
        // outcome manifest instead of being killed on teardown.
        let preserve_processes = rt
            .subagent_mux_template
            .as_ref()
            .is_some_and(|tpl| tpl.preserve_processes_on_exit);
        let child_mux: Option<Arc<MuxSessionManager>> =
            if let Some(tpl) = &rt.subagent_mux_template {
                let mut child_mux_cfg = tpl.mux_config.clone();
                if sub_budget.max_wall_secs > 0 {
                    child_mux_cfg = child_mux_cfg
                        .with_outer_tool_timeout_ms(sub_budget.max_wall_secs.saturating_mul(1_000));
                }
                let mgr = MuxSessionManager::new(child_mux_cfg, &sub_work_dir).map_err(
                    |e| {
                        CoreError::plugin(
                            PLUGIN_ID,
                            format!("failed to initialize isolated subagent mux manager: {e}"),
                        )
                    },
                )?;
                if tpl.preserve_processes_on_exit {
                    mgr.set_preserve_on_drop(true);
                }
                Some(Arc::new(mgr))
            } else {
                None
            };

        let child_comm_hub_opt: Option<Arc<SubagentCommHub>> = nested_child_cap.map(|child_cap| {
            let mut hub = SubagentCommHub::new(
                self.comm_hub.is_subagent_to_leader_enabled(),
                self.comm_hub.is_leader_to_subagent_enabled(),
                Some(Arc::clone(&sub_session)),
            )
            .with_max_active_running(child_cap)
            .with_max_wait_timeout_secs(45);
            if let Some((ref notify, ref pending)) = parent_steer_signal {
                hub = hub.with_parent_steer_signal(Arc::clone(notify), Arc::clone(pending));
            }
            Arc::new(hub)
        });
        let child_delegate_opt: Option<Arc<OrchestratorSubagentDelegate>> =
            if let (Some(child_cap), Some(child_hub)) = (nested_child_cap, &child_comm_hub_opt) {
                let mut child_rt = rt.clone();
                // Leaf helpers stay ephemeral (in-memory log, clean process teardown) so they
                // never overwrite top-level sticky-resume logs or leak orphan tmux sessions.
                child_rt.subagent_logs_dir = None;
                child_rt
                    .base_plugins
                    .retain(|p| p.metadata().id != "desktop_delegation_progress");
                if let Some(ref mut tpl) = child_rt.subagent_mux_template {
                    tpl.preserve_processes_on_exit = false;
                }
                let mut child_opts = self.options.clone();
                child_opts.max_concurrent_workers = child_cap;
                child_opts.parent_session = Some(Arc::clone(&sub_session));
                child_opts.native_runtime = Some(child_rt);
                child_opts.acp_delegate = None;
                child_opts.room_dispatcher = None;
                child_opts.sticky_resume_enabled = false;
                child_opts.subagent_max_steps = if sub_budget.max_steps == 0 {
                    0
                } else {
                    u32::try_from(sub_budget.max_steps).unwrap_or(120).clamp(1, 120)
                };
                if sub_budget.max_wall_secs > 0 {
                    child_opts.default_hypothesis_timeout_secs =
                        sub_budget.max_wall_secs.clamp(1, 900);
                }
                let child_parent_deadline = (sub_budget.max_wall_secs > 0)
                    .then(|| Instant::now() + Duration::from_secs(sub_budget.max_wall_secs));
                Some(Arc::new(OrchestratorSubagentDelegate {
                    config: self.config.clone(),
                    // Empty executor registry forces nested leaf helpers onto the sandboxed
                    // in-process native engine (never bypassing depth-2 work_dir/env guards).
                    executor_registry: Arc::new(ExecutorRegistry::new()),
                    fallback_blackboard: Arc::clone(&self.fallback_blackboard),
                    // Fresh parallel_sem/serial_mutex (no parent-child deadlock) + shared
                    // RateLimitTracker and process-wide non-blocking frontier_sem quota.
                    gate: self.gate.child_gate(child_cap),
                    options: child_opts,
                    comm_hub: Arc::clone(child_hub),
                    room_dispatcher_slot: Arc::new(RwLock::new(None)),
                    nesting_depth: spawned_depth,
                    parent_deadline: child_parent_deadline,
                }))
            } else {
                None
            };

        let mut child_steering_mounted = false;
        let sub_tool_registry = {
            let cloned = rt
                .tool_registry
                .read()
                .map_err(|_| CoreError::InvalidState("tool registry lock poisoned".to_owned()))?
                .clone();
            let mut reg = cloned;
            if let (Some(tpl), Some(mux)) = (&rt.subagent_mux_template, &child_mux) {
                if reg.unregister("bash_pty") {
                    let mut bash_tool =
                        BashPtyTool::new().with_unsandboxed_fallback(tpl.unsandboxed_fallback);
                    if let Some(detach_cfg) = tpl.auto_detach {
                        bash_tool = bash_tool.with_mux_detach(Arc::clone(mux), detach_cfg);
                    }
                    reg.register_builtin(Arc::new(bash_tool))?;
                }
                if reg.unregister("mux_session") {
                    reg.register_builtin(Arc::new(MuxSessionTool::new(Arc::clone(mux))))?;
                }
            }
            if let (Some(child_delegate), Some(child_hub)) =
                (&child_delegate_opt, &child_comm_hub_opt)
            {
                // Preserve bit-for-bit identical ToolSpecs with parent `shared_reg` so
                // `PrefixStabilityGuard` remains at epoch 0 across depth-1 and depth-2 runs,
                // while runtime limits (max 3 concurrent, clamped steps/wall) enforce in `child_delegate`.
                let existing_spawn = reg.get_registered("spawn_subagent").map(|r| {
                    let props = r.spec.parameters_schema.get("properties");
                    (
                        props.and_then(|p| p.get("isolation")).is_some(),
                        props.and_then(|p| p.get("max_tokens")).is_some(),
                    )
                });
                let (parent_room_isolation, parent_budget_controls) =
                    existing_spawn.unwrap_or((false, self.options.expose_subagent_budget_controls));
                let bare_registry = existing_spawn.is_none();
                let child_delegate_dyn: Arc<dyn SubagentDelegate> =
                    Arc::clone(child_delegate) as Arc<dyn SubagentDelegate>;
                let child_spawn = SpawnSubagentTool::new(child_delegate_dyn)
                    .with_caps(
                        self.options.subagent_max_steps,
                        self.options.subagent_max_token_budget_pct,
                    )
                    .with_max_wall_secs_cap(self.options.default_hypothesis_timeout_secs)
                    .with_default_strategy(self.options.subagent_default_strategy)
                    .with_room_isolation(parent_room_isolation)
                    .with_budget_controls(parent_budget_controls);
                let _ = reg.unregister("spawn_subagent");
                reg.register_for_plugin(PLUGIN_ID, Arc::new(child_spawn))?;
                if reg.unregister("wait_subagent") || bare_registry {
                    reg.register_for_plugin(
                        PLUGIN_ID,
                        Arc::new(WaitSubagentTool {
                            comm_hub: Arc::clone(child_hub),
                        }),
                    )?;
                }
                if reg.unregister("steer_subagent")
                    || (bare_registry && self.config.leader_to_subagent_steering)
                {
                    child_steering_mounted = self.config.leader_to_subagent_steering;
                    reg.register_for_plugin(
                        PLUGIN_ID,
                        Arc::new(SteerSubagentTool {
                            comm_hub: Arc::clone(child_hub),
                            room_dispatcher: None,
                            room_dispatcher_slot: None,
                        }),
                    )?;
                }
            }
            if allow_message_leader {
                reg.unregister("message_leader");
                reg.register_for_plugin(
                    PLUGIN_ID,
                    Arc::new(MessageLeaderTool {
                        comm_hub: Arc::clone(&self.comm_hub),
                        subagent_id: subagent_id.to_owned(),
                        role: role.clone(),
                    }),
                )?;
            }
            Arc::new(RwLock::new(reg))
        };

        let pm = Arc::new(PluginManager::new(1));
        let has_isolated_m13 = rt.output_compressor.is_some();
        for base in &rt.base_plugins {
            let id = base.metadata().id.as_str();
            if id == PLUGIN_ID {
                continue;
            }
            if has_isolated_m13 && id == crate::m13_output_compressor::PLUGIN_ID {
                continue;
            }
            let mut tmp_reg = qioqio_core::ToolRegistry::new();
            let _ = pm.mount(Arc::clone(base), &mut tmp_reg);
        }
        if let Some(comp) = &rt.output_compressor {
            let mut tmp_reg = qioqio_core::ToolRegistry::new();
            let child_comp = if let Some(mux) = &child_mux {
                comp.clone_for_subagent(Some(Arc::clone(mux)))
            } else {
                comp.clone_without_slot_clock()
            };
            let _ = pm.mount(Arc::new(child_comp), &mut tmp_reg);
        }
        {
            let mut scope_reg = qioqio_core::ToolRegistry::new();
            pm.mount(
                Arc::new(
                    SubagentScopePlugin::new(req.strategy)
                        .with_message_leader(allow_message_leader)
                        .with_nested_subagents(
                            allow_nested,
                            child_steering_mounted,
                            child_comm_hub_opt.clone(),
                        )
                        .with_comm_telemetry(Arc::clone(&self.comm_hub), subagent_id.to_owned()),
                ),
                &mut scope_reg,
            )?;
        }

        let mut merged_env = ctx.env.clone();
        if let Some(tier_env) = rt
            .tier_envs
            .get(&effective_tier)
            .or_else(|| rt.tier_envs.get(&ModelTier::Default))
        {
            for stale in [
                "QIOQIO_LLM_URL",
                "QIOQIO_LLM_MODEL",
                "QIOQIO_LLM_KEY",
                "QIOQIO_LLM_KEYS",
                "QIOQIO_LLM_API_KEY",
                "QIOQIO_LLM_PROTOCOL",
            ] {
                merged_env.remove(stale);
            }
            for (k, v) in tier_env {
                merged_env.insert(k.clone(), v.clone());
            }
        }
        for (k, v) in &effective_req_env {
            if spawned_depth >= 2
                && is_protected_nested_env_key(k, &self.options.protected_nested_env_prefixes)
            {
                continue;
            }
            merged_env.insert(k.clone(), v.clone());
        }
        merged_env.insert(
            "QIOQIO_SUBAGENT_DEPTH".to_owned(),
            spawned_depth.to_string(),
        );

        let exec_ctx = ExecutionContext {
            session_id,
            agent_id: AgentId::from_string(format!("subagent-{role}")),
            workspace_root: sub_workspace_root,
            work_dir: sub_work_dir.clone(),
            session: Arc::clone(&sub_session),
            event_log: Arc::clone(&log),
            blackboard: Arc::clone(&self.fallback_blackboard),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            plugin_manager: Some(Arc::clone(&pm)),
            tool_registry: Some(Arc::clone(&sub_tool_registry)),
            blackboard_path: None,
            env: merged_env,
            cancel_rx: Some(sub_cancel_rx.clone()),
        };

        let tier_meta_str = if req.model_tier.is_none()
            && rt.route_read_only_to_fast_model
            && req.strategy == SubagentStrategy::StaticSearch
        {
            "fast"
        } else {
            effective_tier.as_str()
        };
        let effective_model = rt
            .tier_models
            .get(&effective_tier)
            .or_else(|| rt.tier_models.get(&ModelTier::Default))
            .cloned()
            .unwrap_or_else(|| self.config.default_model.clone());
        let task = AgentTask {
            task_id: TaskId::new(),
            prompt: Self::build_scoped_prompt_with_nesting(
                req,
                false,
                allow_message_leader,
                spawned_depth,
                nested_child_cap,
            ),
            role: req
                .roster_role
                .clone()
                .unwrap_or_else(|| "subagent".to_owned()),
            static_system_prefix: self.config.default_static_prefix.clone(),
            model: effective_model,
            budget: sub_budget,
            metadata: BTreeMap::from([("tier".to_owned(), serde_json::json!(tier_meta_str))]),
        };

        let mut sub_engine_cfg = rt.engine_config.clone();
        if let Some(cap) = req.compaction_max_tokens.filter(|&v| v > 0) {
            sub_engine_cfg.compaction_token_threshold = Some(cap);
        }
        let sub_dispatcher: Arc<dyn qioqio_core::ToolDispatcher> =
            Arc::new(super::SoftPolicyToolDispatcher::new(Arc::clone(&sub_session)));
        let engine = HarnessEngine::new(
            selected_llm,
            pm,
            sub_tool_registry,
            sub_dispatcher,
        )
        .with_config(sub_engine_cfg);

        // `max_wall_secs == 0` disables wall-clock timeout for subagents (unlimited).
        // For bounded long-running subagents (>= 120s), grant a bounded 30s grace window beyond
        // `engine.run`'s own `max_wall_secs` check so an in-flight handoff wrap-up response
        // can finish streaming cleanly instead of being dropped mid-sentence.
        let hard_timeout = if sub_budget.max_wall_secs == 0 {
            None
        } else {
            let timeout = Duration::from_secs(sub_budget.max_wall_secs);
            Some(if sub_budget.max_wall_secs >= 120 {
                timeout + Duration::from_secs(30)
            } else {
                timeout
            })
        };

        // Inject a pre-deadline handoff steering nudge so long-running subagents can report
        // current progress, live scripts/sessions, and workspace handoff paths before hitting
        // their wall-clock cap.
        let wrapup_guard = if sub_budget.max_wall_secs >= 120 {
            let lead_secs = (sub_budget.max_wall_secs / 5).clamp(60, 150);
            let fire_after = Duration::from_secs(sub_budget.max_wall_secs.saturating_sub(lead_secs));
            let wrapup_session = Arc::clone(&sub_session);
            let keep_note = if preserve_processes {
                "Do NOT kill healthy running background scripts or tunnels — leave them alive in mux_session for the successor."
            } else {
                "Stop temporary background processes cleanly unless explicitly handed off."
            };
            let handle = tokio::spawn(async move {
                tokio::time::sleep(fire_after).await;
                let msg = format!(
                    "[SYSTEM HANDOFF WRAP-UP — ~{lead_secs}s remaining before wall-clock limit] \
Stop starting new exploratory branches or tool loops. Immediately emit a concise structured handoff report as your FINAL response \
(skip extra tool calls so it settles cleanly before the cutoff) covering: \
(1) current status, verified progress & dead ends, \
(2) ALL live background scripts/sessions still running (exact mux session IDs, socket paths, PIDs, commands, log/progress file paths), \
(3) active workspace files/state paths to reuse, and \
(4) exact next steps for the successor. {keep_note}"
                );
                let _ = wrapup_session
                    .push_steering(SteeringMessage::new(msg, "subagent_wrapup"))
                    .await;
            });
            CancelBridgeGuard(Some(handle))
        } else {
            CancelBridgeGuard(None)
        };

        enum SubagentSelectOutcome {
            Cancelled,
            TimedOut,
            Finished(Box<CoreResult<qioqio_core::AgentRunOutcome>>),
        }

        let child_hub_for_drain = child_comm_hub_opt.clone();
        let child_subtree_guard = child_comm_hub_opt.map(|child_hub| ChildSubtreeCancelGuard {
            parent_cancel_tx: child_cleanup_cancel_tx,
            child_comm_hub: child_hub,
        });

        let selected = tokio::select! {
            biased;
            _ = async {
                if *sub_cancel_rx.borrow() {
                    return;
                }
                let _ = sub_cancel_rx.changed().await;
            } => SubagentSelectOutcome::Cancelled,
            _ = async {
                match hard_timeout {
                    Some(ht) => tokio::time::sleep(ht).await,
                    None => std::future::pending::<()>().await,
                }
            } => SubagentSelectOutcome::TimedOut,
            res = engine.run_with_initial_messages(task, prior_history, &exec_ctx) => {
                SubagentSelectOutcome::Finished(Box::new(res))
            }
        };
        drop(wrapup_guard);
        drop(child_subtree_guard);
        if let Some(child_hub) = child_hub_for_drain {
            // Brief bounded drain so cancelled leaf helpers finish `child_mux.cleanup_all()`
            // before the parent worker hands the workspace/container back to its leader.
            let _ = child_hub
                .wait_for(None, Duration::from_secs(2), false)
                .await;
        }

        let preserved_manifest = if preserve_processes {
            match &child_mux {
                Some(mux) => mux.live_handoff_manifest().await,
                None => None,
            }
        } else {
            // Deterministically tear down every mux_session and bg_* process owned by this
            // subagent on all exit paths when preservation is disabled.
            if let Some(mux) = &child_mux {
                let _ = mux.cleanup_all().await;
            }
            None
        };

        let attach_manifest = |mut summary: String| -> String {
            if let Some(manifest) = &preserved_manifest {
                if !summary.is_empty() {
                    summary.push_str("\n\n");
                }
                summary.push_str(manifest);
            }
            summary
        };

        let attach_budget_handoff = |mut summary: String, reason: &str| -> String {
            if meta_path.is_some() && self.options.sticky_resume_enabled {
                if !summary.is_empty() {
                    summary.push_str("\n\n");
                }
                summary.push_str(&format!(
                    "[Subagent Budget Handoff — Resumable]\n\
Limit reached: {reason}\n\
Persisted subagent_id: {subagent_id}\n\
Leader action: Summarize the verified stage progress above for the user, and use `ask_user` to ask whether to continue via `spawn_subagent(resume_subagent_id=\"{subagent_id}\", ...)` with an extended or unlimited budget, or stop here."
                ));
            }
            summary
        };

        let run_res = match selected {
            SubagentSelectOutcome::Cancelled => {
                if let Some(ref mp) = meta_path {
                    update_subagent_meta_status(mp, subagent_id, &role, &sub_work_dir, "aborted");
                }
                let salvaged = salvage_subagent_log(&log).await;
                let summary = format_salvaged_summary(
                    "Subagent cancelled by parent/global cancellation signal.".to_owned(),
                    &salvaged,
                );
                return Ok(SubagentOutcome {
                    summary: attach_manifest(summary),
                    evidence_event_ids: salvaged.evidence_event_ids,
                    file_line_refs: Vec::new(),
                    used_steps: salvaged.used_steps,
                    used_tokens: salvaged.used_tokens,
                    serialized_due_to_429: false,
                    aborted: true,
                    subagent_id: Some(subagent_id.to_owned()),
                    effective_model_tier: Some(effective_tier),
                    frontier_slot_busy,
                    branch_group_id: req.branch_group_id.clone(),
                });
            }
            SubagentSelectOutcome::TimedOut => {
                if let Some(ref mp) = meta_path {
                    update_subagent_meta_status(mp, subagent_id, &role, &sub_work_dir, "aborted");
                }
                let salvaged = salvage_subagent_log(&log).await;
                let timeout_reason = format!(
                    "Subagent hypothesis timed out after {}s.",
                    sub_budget.max_wall_secs
                );
                let summary = format_salvaged_summary(timeout_reason.clone(), &salvaged);
                return Ok(SubagentOutcome {
                    summary: attach_budget_handoff(attach_manifest(summary), &timeout_reason),
                    evidence_event_ids: salvaged.evidence_event_ids,
                    file_line_refs: Vec::new(),
                    used_steps: salvaged.used_steps,
                    used_tokens: salvaged.used_tokens,
                    serialized_due_to_429: false,
                    aborted: true,
                    subagent_id: Some(subagent_id.to_owned()),
                    effective_model_tier: Some(effective_tier),
                    frontier_slot_busy,
                    branch_group_id: req.branch_group_id.clone(),
                });
            }
            SubagentSelectOutcome::Finished(res) => *res,
        };

        match run_res {
            Ok(outcome) => {
                let mut evidence_event_ids = collect_evidence_ids(&log).await;
                if let Some(head) = &outcome.head_event_id {
                    let s = head.to_string();
                    if !evidence_event_ids.contains(&s) {
                        evidence_event_ids.push(s);
                    }
                }
                let final_text = if outcome.final_output.trim().is_empty() {
                    let salvaged = salvage_subagent_log(&log).await;
                    let headline = match &outcome.termination {
                        RunTermination::BudgetExceeded { reason } => {
                            format!("Subagent stopped on budget limit ({reason}).")
                        }
                        RunTermination::Cancelled => "Subagent cancelled.".to_owned(),
                        _ => "Subagent finished with empty final output.".to_owned(),
                    };
                    format_salvaged_summary(headline, &salvaged)
                } else {
                    outcome.final_output
                };
                let file_line_refs = CitationVerifier::extract_citations(&final_text)
                    .into_iter()
                    .map(|c| c.raw)
                    .collect();
                let aborted = matches!(
                    outcome.termination,
                    RunTermination::Cancelled | RunTermination::BudgetExceeded { .. }
                );
                if let Some(ref mp) = meta_path {
                    update_subagent_meta_status(
                        mp,
                        subagent_id,
                        &role,
                        &sub_work_dir,
                        if aborted { "aborted" } else { "completed" },
                    );
                }
                let budget_reason = match &outcome.termination {
                    RunTermination::BudgetExceeded { reason } => Some(reason.clone()),
                    _ => None,
                };
                let summary = attach_manifest(final_text);
                let summary = if let Some(reason) = &budget_reason {
                    attach_budget_handoff(summary, reason)
                } else {
                    summary
                };
                Ok(SubagentOutcome {
                    summary,
                    evidence_event_ids,
                    file_line_refs,
                    used_steps: u32::try_from(outcome.steps).unwrap_or(u32::MAX),
                    used_tokens: outcome.usage.total_tokens(),
                    serialized_due_to_429: false,
                    aborted,
                    subagent_id: Some(subagent_id.to_owned()),
                    effective_model_tier: Some(effective_tier),
                    frontier_slot_busy,
                    branch_group_id: req.branch_group_id.clone(),
                })
            }
            Err(CoreError::BudgetExceeded(reason)) => {
                if let Some(ref mp) = meta_path {
                    update_subagent_meta_status(mp, subagent_id, &role, &sub_work_dir, "aborted");
                }
                let salvaged = salvage_subagent_log(&log).await;
                let summary = format_salvaged_summary(
                    format!("Subagent stopped on budget limit ({reason})."),
                    &salvaged,
                );
                let file_line_refs = CitationVerifier::extract_citations(&summary)
                    .into_iter()
                    .map(|c| c.raw)
                    .collect();
                Ok(SubagentOutcome {
                    summary: attach_budget_handoff(attach_manifest(summary), &reason),
                    evidence_event_ids: salvaged.evidence_event_ids,
                    file_line_refs,
                    used_steps: salvaged.used_steps,
                    used_tokens: salvaged.used_tokens,
                    serialized_due_to_429: false,
                    aborted: true,
                    subagent_id: Some(subagent_id.to_owned()),
                    effective_model_tier: Some(effective_tier),
                    frontier_slot_busy,
                    branch_group_id: req.branch_group_id.clone(),
                })
            }
            Err(CoreError::Cancelled) => {
                if let Some(ref mp) = meta_path {
                    update_subagent_meta_status(mp, subagent_id, &role, &sub_work_dir, "aborted");
                }
                let salvaged = salvage_subagent_log(&log).await;
                let summary =
                    format_salvaged_summary("Subagent cancelled.".to_owned(), &salvaged);
                Ok(SubagentOutcome {
                    summary: attach_manifest(summary),
                    evidence_event_ids: salvaged.evidence_event_ids,
                    file_line_refs: Vec::new(),
                    used_steps: salvaged.used_steps,
                    used_tokens: salvaged.used_tokens,
                    serialized_due_to_429: false,
                    aborted: true,
                    subagent_id: Some(subagent_id.to_owned()),
                    effective_model_tier: Some(effective_tier),
                    frontier_slot_busy,
                    branch_group_id: req.branch_group_id.clone(),
                })
            }
            Err(err) => {
                if let Some(ref mp) = meta_path {
                    update_subagent_meta_status(mp, subagent_id, &role, &sub_work_dir, "failed");
                }
                let salvaged = salvage_subagent_log(&log).await;
                let summary = format_salvaged_summary(
                    format!("Subagent failed with error: {err}"),
                    &salvaged,
                );
                *failure_outcome_out = Some(SubagentOutcome {
                    summary: attach_manifest(summary),
                    evidence_event_ids: salvaged.evidence_event_ids,
                    file_line_refs: Vec::new(),
                    used_steps: salvaged.used_steps,
                    used_tokens: salvaged.used_tokens,
                    serialized_due_to_429: false,
                    aborted: true,
                    subagent_id: Some(subagent_id.to_owned()),
                    effective_model_tier: Some(effective_tier),
                    frontier_slot_busy,
                    branch_group_id: req.branch_group_id.clone(),
                });
                Err(err)
            }
        }
    }

    fn aborted_outcome(
        subagent_id: &str,
        req: &SubagentRequest,
        summary: impl Into<String>,
    ) -> SubagentOutcome {
        SubagentOutcome {
            summary: summary.into(),
            evidence_event_ids: Vec::new(),
            file_line_refs: Vec::new(),
            used_steps: 0,
            used_tokens: 0,
            serialized_due_to_429: false,
            aborted: true,
            subagent_id: Some(subagent_id.to_owned()),
            effective_model_tier: Some(req.model_tier.unwrap_or_default()),
            frontier_slot_busy: false,
            branch_group_id: req.branch_group_id.clone(),
        }
    }

    async fn run_spawn_with_id(
        &self,
        subagent_id: String,
        ctx: &ToolContext,
        req: SubagentRequest,
    ) -> CoreResult<SubagentOutcome> {
        let mut finish_guard = SubagentFinishGuard::new(Arc::clone(&self.comm_hub), subagent_id.clone());

        if ctx.is_cancelled() {
            let outcome = Self::aborted_outcome(&subagent_id, &req, "Subagent cancelled before start.");
            finish_guard.settle(SubagentStatus::Aborted, Some(outcome.clone()));
            return Ok(outcome);
        }
        if ctx.read_only && req.strategy == SubagentStrategy::CompileExec {
            let err_msg = "read-only context forbids compile_exec subagent";
            finish_guard.settle(
                SubagentStatus::Failed,
                Some(Self::aborted_outcome(
                    &subagent_id,
                    &req,
                    format!("Subagent failed with error: {err_msg}"),
                )),
            );
            return Err(CoreError::SafetyViolation(err_msg.to_owned()));
        }

        let sub_budget = self.compute_subagent_budget(&req).await;
        let executor_key = req.executor.trim().to_owned();
        let failure_outcome_slot: Arc<std::sync::Mutex<Option<SubagentOutcome>>> =
            Arc::new(std::sync::Mutex::new(None));
        let failure_outcome_writer = Arc::clone(&failure_outcome_slot);

        let gated_res = self
            .gate
            .run_gated_with_cancel(ctx.cancel.clone(), || async {
                if let Some(adapter_name) = executor_key.strip_prefix("acp:") {
                    if let Some(acp) = &self.options.acp_delegate {
                        return acp.spawn_acp(adapter_name, ctx, req.clone()).await;
                    }
                    if let Some(exec) = self.find_executor_for_target(&executor_key) {
                        return self
                            .run_registered_executor(&subagent_id, exec, ctx, &req, sub_budget)
                            .await;
                    }
                    return Err(CoreError::NotFound(format!(
                        "ACP subagent adapter '{adapter_name}' not found"
                    )));
                }

                if executor_key == "native" {
                    if self.options.native_runtime.is_some() {
                        let mut fail_out = None;
                        let res = self
                            .run_native_engine(
                                &subagent_id,
                                ctx,
                                &req,
                                sub_budget,
                                &mut fail_out,
                            )
                            .await;
                        if let Some(outcome) = fail_out
                            && let Ok(mut guard) = failure_outcome_writer.lock()
                        {
                            *guard = Some(outcome);
                        }
                        return res;
                    }
                    if let Some(exec) = self.find_executor_for_target("native") {
                        return self
                            .run_registered_executor(&subagent_id, exec, ctx, &req, sub_budget)
                            .await;
                    }
                    return Err(CoreError::NotFound(
                        "no native_runtime or native AgentExecutor registered".to_owned(),
                    ));
                }

                if let Some(exec) = self.find_executor_for_target(&executor_key) {
                    return self
                        .run_registered_executor(&subagent_id, exec, ctx, &req, sub_budget)
                        .await;
                }

                Err(CoreError::NotFound(format!(
                    "subagent executor '{executor_key}' not found"
                )))
            })
            .await;

        match gated_res {
            Ok((mut outcome, serialized)) => {
                outcome.serialized_due_to_429 |= serialized;
                if outcome.subagent_id.is_none() {
                    outcome.subagent_id = Some(subagent_id.clone());
                }
                if outcome.effective_model_tier.is_none() {
                    outcome.effective_model_tier = Some(req.model_tier.unwrap_or_default());
                }
                if outcome.branch_group_id.is_none() {
                    outcome.branch_group_id = req.branch_group_id.clone();
                }
                let status = if outcome.aborted {
                    SubagentStatus::Aborted
                } else {
                    SubagentStatus::Completed
                };
                finish_guard.settle(status, Some(outcome.clone()));
                Ok(outcome)
            }
            Err(CoreError::Cancelled) => {
                let outcome = failure_outcome_slot
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(|| {
                        Self::aborted_outcome(&subagent_id, &req, "Subagent cancelled while queued.")
                    });
                finish_guard.settle(SubagentStatus::Aborted, Some(outcome.clone()));
                Ok(outcome)
            }
            Err(err) => {
                let salvaged = failure_outcome_slot
                    .lock()
                    .ok()
                    .and_then(|mut g| g.take())
                    .unwrap_or_else(|| {
                        Self::aborted_outcome(
                            &subagent_id,
                            &req,
                            format!("Subagent failed with error: {err}"),
                        )
                    });
                finish_guard.settle(SubagentStatus::Failed, Some(salvaged));
                Err(err)
            }
        }
    }

    fn prepare_spawn_registration(&self, req: &SubagentRequest) -> CoreResult<String> {
        if self.nesting_depth >= 1 {
            let exec_norm = req.executor.trim().to_ascii_lowercase();
            if !exec_norm.is_empty() && exec_norm != "native" {
                return Err(CoreError::tool(
                    "spawn_subagent",
                    format!(
                        "nested leaf subagents only support the 'native' executor (got '{}')",
                        req.executor
                    ),
                ));
            }
        }
        if let Some(ref resume_id) = req.resume_subagent_id {
            if !self.options.sticky_resume_enabled {
                let msg = "sticky resume is disabled in M11 configuration".to_owned();
                if self.nesting_depth >= 1 {
                    return Err(CoreError::tool("spawn_subagent", msg));
                }
                return Err(CoreError::SafetyViolation(msg));
            }
            let exec_norm = req.executor.trim().to_ascii_lowercase();
            if !exec_norm.is_empty() && exec_norm != "native" {
                return Err(CoreError::tool(
                    "spawn_subagent",
                    format!(
                        "resume_subagent_id is only supported for the 'native' executor (got '{}')",
                        req.executor
                    ),
                ));
            }
            let validated = validate_resume_subagent_id(resume_id)?;
            let Some(logs_dir) = self
                .options
                .native_runtime
                .as_ref()
                .and_then(|rt| rt.subagent_logs_dir.as_ref())
            else {
                return Err(CoreError::InvalidState(
                    "subagent_logs_dir is not configured for sticky resume".to_owned(),
                ));
            };
            let log_path = logs_dir.join(&validated).join("events.jsonl");
            if !log_path.is_file() {
                return Err(CoreError::NotFound(format!(
                    "cannot resume subagent '{validated}': persisted log '{}' not found",
                    log_path.display()
                )));
            }
        }
        if req.branch_group_id.is_some() && !self.options.hypothesis_branching_enabled {
            let msg = "hypothesis branching is disabled in M11 configuration".to_owned();
            if self.nesting_depth >= 1 {
                return Err(CoreError::tool("spawn_subagent", msg));
            }
            return Err(CoreError::SafetyViolation(msg));
        }

        let role = req
            .roster_role
            .clone()
            .unwrap_or_else(|| "worker".to_owned());
        let subagent_id = match req.resume_subagent_id.as_deref() {
            Some(id) => validate_resume_subagent_id(id)?,
            None => self.comm_hub.allocate_id(&role),
        };
        let preview: String = req.task.chars().take(120).collect();
        self.comm_hub.pre_register_branch_pending(
            subagent_id.clone(),
            role,
            req.executor.clone(),
            preview,
            req.branch_group_id.clone(),
            req.cancel_siblings_on_success,
            self.options.max_active_branches_per_group,
        )?;
        Ok(subagent_id)
    }
}

struct SubagentPathGrantsGuard(SessionId);

impl SubagentPathGrantsGuard {
    fn inherit_from(parent_sid: &SessionId, child_sid: &SessionId, extra_writable: &Path) -> Self {
        let mut parent_reads =
            qioqio_tools::explicit_read_grants::list_session_read_grants(parent_sid);
        let mut parent_writes =
            qioqio_tools::approved_write_scope::list_session_writable_roots(parent_sid);
        let canon_wd = std::fs::canonicalize(extra_writable)
            .unwrap_or_else(|_| extra_writable.to_path_buf());
        if !parent_reads.contains(&canon_wd) {
            parent_reads.push(canon_wd.clone());
        }
        if !parent_writes.contains(&canon_wd) {
            parent_writes.push(canon_wd);
        }
        if !parent_reads.is_empty() {
            qioqio_tools::explicit_read_grants::grant_session_read_paths(child_sid, parent_reads);
        }
        if !parent_writes.is_empty() {
            qioqio_tools::approved_write_scope::grant_session_writable_roots(
                child_sid,
                parent_writes,
            );
        }
        Self(child_sid.clone())
    }
}

impl Drop for SubagentPathGrantsGuard {
    fn drop(&mut self) {
        qioqio_tools::explicit_read_grants::clear_session_read_grants(&self.0);
        qioqio_tools::approved_write_scope::clear_session_writable_roots(&self.0);
    }
}

pub(super) fn resolve_subagent_work_dir(
    ctx: &ToolContext,
    req: &SubagentRequest,
) -> CoreResult<(PathBuf, PathBuf)> {
    let Some(raw_wd) = req.work_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((ctx.workspace_root.clone(), ctx.work_dir.clone()));
    };
    let candidate = PathBuf::from(raw_wd);
    let resolved = if candidate.is_absolute() {
        candidate
    } else {
        ctx.work_dir.join(candidate)
    };
    if !resolved.is_dir() {
        return Err(CoreError::tool(
            "spawn_subagent",
            format!("work_dir '{}' does not exist or is not a directory", resolved.display()),
        ));
    }
    let canon = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    let canon_ws =
        std::fs::canonicalize(&ctx.workspace_root).unwrap_or_else(|_| ctx.workspace_root.clone());
    let ws_root = if canon.starts_with(&canon_ws) {
        canon_ws
    } else {
        canon.clone()
    };
    Ok((ws_root, canon))
}

pub(super) async fn collect_evidence_ids(log: &Arc<dyn EventLog>) -> Vec<String> {
    match log.all_events().await {
        Ok(events) => events
            .into_iter()
            .filter(|ev| {
                matches!(
                    ev.payload,
                    EventPayload::ToolResult { .. } | EventPayload::VerificationResult { .. }
                )
            })
            .map(|ev| ev.id.to_string())
            .collect(),
        Err(_) => Vec::new(),
    }
}

pub(super) struct SalvagedLogProgress {
    evidence_event_ids: Vec<String>,
    pub(super) used_steps: u32,
    pub(super) used_tokens: u64,
    last_assistant_text: Option<String>,
    recent_tools: Vec<String>,
}

fn truncate_chars_compact(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push_str("...[truncated]");
    out
}

pub(super) async fn salvage_subagent_log(log: &Arc<dyn EventLog>) -> SalvagedLogProgress {
    const MAX_RECENT_TOOLS: usize = 4;
    const MAX_ASSISTANT_CHARS: usize = 1200;
    const MAX_TOOL_PREVIEW_CHARS: usize = 90;

    let events = match log.all_events().await {
        Ok(ev) => ev,
        Err(_) => {
            return SalvagedLogProgress {
                evidence_event_ids: Vec::new(),
                used_steps: 0,
                used_tokens: 0,
                last_assistant_text: None,
                recent_tools: Vec::new(),
            };
        }
    };

    let mut evidence_event_ids = Vec::new();
    let mut used_steps: u32 = 0;
    let mut used_tokens: u64 = 0;
    let mut last_assistant_text: Option<String> = None;
    let mut recent_tools: Vec<String> = Vec::new();

    for ev in &events {
        match &ev.payload {
            EventPayload::ModelResponse { content, usage, .. } => {
                used_steps = used_steps.saturating_add(1);
                used_tokens = used_tokens.saturating_add(usage.total_tokens());
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    last_assistant_text = Some(truncate_chars_compact(trimmed, MAX_ASSISTANT_CHARS));
                }
            }
            EventPayload::ToolCall {
                tool_name,
                arguments,
                ..
            } => {
                let preview_src = arguments
                    .get("command")
                    .or_else(|| arguments.get("path"))
                    .or_else(|| arguments.get("query"))
                    .or_else(|| arguments.get("url"))
                    .or_else(|| arguments.get("message"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.replace('\n', " "))
                    .unwrap_or_else(|| arguments.to_string());
                let compact = truncate_chars_compact(&preview_src, MAX_TOOL_PREVIEW_CHARS);
                if recent_tools.len() >= MAX_RECENT_TOOLS {
                    recent_tools.remove(0);
                }
                recent_tools.push(format!("{tool_name}({compact})"));
            }
            EventPayload::ToolResult { .. } | EventPayload::VerificationResult { .. } => {
                evidence_event_ids.push(ev.id.to_string());
            }
            _ => {}
        }
    }

    SalvagedLogProgress {
        evidence_event_ids,
        used_steps,
        used_tokens,
        last_assistant_text,
        recent_tools,
    }
}

pub(super) fn format_salvaged_summary(headline: String, salvaged: &SalvagedLogProgress) -> String {
    if salvaged.used_steps == 0
        && salvaged.last_assistant_text.is_none()
        && salvaged.recent_tools.is_empty()
    {
        return headline;
    }
    let mut out = headline;
    out.push_str("\n\n[Salvaged Partial Progress]\n");
    out.push_str(&format!(
        "steps_completed={} tokens_used={}",
        salvaged.used_steps, salvaged.used_tokens
    ));
    if !salvaged.recent_tools.is_empty() {
        out.push_str(&format!("\nrecent_tools: {}", salvaged.recent_tools.join(" ; ")));
    }
    if let Some(note) = &salvaged.last_assistant_text {
        out.push_str(&format!("\nlast_assistant_note:\n{note}"));
    }
    out
}

#[async_trait]
impl SubagentDelegate for OrchestratorSubagentDelegate {
    async fn spawn(&self, ctx: &ToolContext, req: SubagentRequest) -> CoreResult<SubagentOutcome> {
        if let Some((dispatcher, handle)) = self.resolve_room_member(&req)? {
            if ctx.is_cancelled() {
                return Ok(SubagentOutcome {
                    summary: format!("Room member @{handle} dispatch cancelled before start."),
                    evidence_event_ids: Vec::new(),
                    file_line_refs: Vec::new(),
                    used_steps: 0,
                    used_tokens: 0,
                    serialized_due_to_429: false,
                    aborted: true,
                    subagent_id: None,
                    effective_model_tier: req.model_tier,
                    frontier_slot_busy: false,
                    branch_group_id: req.branch_group_id.clone(),
                });
            }
            let cancel_bridge = super::super::types::ScopedCancelBridge::from_watch(ctx.cancel.clone());
            return dispatcher
                .dispatch_member(&handle, &req, ctx.read_only, cancel_bridge.token())
                .await;
        }
        let subagent_id = self.prepare_spawn_registration(&req)?;
        self.run_spawn_with_id(subagent_id, ctx, req).await
    }

    async fn spawn_background(
        &self,
        ctx: &ToolContext,
        req: SubagentRequest,
    ) -> CoreResult<String> {
        if ctx.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        if let Some((dispatcher, handle)) = self.resolve_room_member(&req)? {
            if req.branch_group_id.is_some() && !self.options.hypothesis_branching_enabled {
                return Err(CoreError::SafetyViolation(
                    "hypothesis branching is disabled in M11 configuration".to_owned(),
                ));
            }
            let subagent_id = self.comm_hub.allocate_id(&handle);
            let preview: String = req.task.chars().take(120).collect();
            self.comm_hub.pre_register_branch_pending(
                subagent_id.clone(),
                handle.clone(),
                "room_member".to_owned(),
                preview.clone(),
                req.branch_group_id.clone(),
                req.cancel_siblings_on_success,
                self.options.max_active_branches_per_group,
            )?;
            let (steer_tx, mut steer_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
            self.comm_hub
                .attach_transport(
                    subagent_id.clone(),
                    handle.clone(),
                    "room_member".to_owned(),
                    preview,
                    LiveSubagentTransport::RoomMember {
                        steer_tx,
                        cancel_tx,
                    },
                )
                .await;

            let comm_hub = Arc::clone(&self.comm_hub);
            let bg_id = subagent_id.clone();
            let bg_handle = handle.clone();
            let parent_cancel = ctx.cancel.clone();
            let force_read_only = ctx.read_only;
            tokio::spawn(async move {
                let mut finish_guard =
                    SubagentFinishGuard::new(Arc::clone(&comm_hub), bg_id.clone());
                let parent_bridge =
                    super::super::types::ScopedCancelBridge::from_watch(parent_cancel);
                let task_cancel = parent_bridge.token();
                let cancel_bridge_token = task_cancel.clone();
                let cancel_check = cancel_rx.clone();
                let steer_dispatcher = Arc::clone(&dispatcher);
                let steer_handle = bg_handle.clone();
                let control_pump = tokio::spawn(async move {
                    let mut cancel_closed = false;
                    let mut steer_closed = false;
                    loop {
                        if cancel_closed && steer_closed {
                            break;
                        }
                        tokio::select! {
                            changed = cancel_rx.changed(), if !cancel_closed => match changed {
                                Ok(()) if *cancel_rx.borrow() => {
                                    cancel_bridge_token.cancel();
                                    break;
                                }
                                Ok(()) => {}
                                Err(_) => cancel_closed = true,
                            },
                            msg = steer_rx.recv(), if !steer_closed => match msg {
                                Some(text) => {
                                    let _ = steer_dispatcher
                                        .steer_member(&steer_handle, Some(&text), false)
                                        .await;
                                }
                                None => steer_closed = true,
                            },
                        }
                    }
                });

                let result = if *cancel_check.borrow() || task_cancel.is_cancelled() {
                    Ok(SubagentOutcome {
                        summary: format!(
                            "Room member @{bg_handle} background dispatch cancelled before start."
                        ),
                        evidence_event_ids: Vec::new(),
                        file_line_refs: Vec::new(),
                        used_steps: 0,
                        used_tokens: 0,
                        serialized_due_to_429: false,
                        aborted: true,
                        subagent_id: Some(bg_id.clone()),
                        effective_model_tier: req.model_tier,
                        frontier_slot_busy: false,
                        branch_group_id: req.branch_group_id.clone(),
                    })
                } else {
                    dispatcher
                        .dispatch_member(&bg_handle, &req, force_read_only, task_cancel.clone())
                        .await
                };
                control_pump.abort();

                match result {
                    Ok(mut outcome) => {
                        if outcome.subagent_id.is_none() {
                            outcome.subagent_id = Some(bg_id.clone());
                        }
                        let status = if outcome.aborted {
                            SubagentStatus::Aborted
                        } else {
                            SubagentStatus::Completed
                        };
                        finish_guard.settle(status, Some(outcome));
                    }
                    Err(err) => {
                        let salvaged = SubagentOutcome {
                            summary: format!("Room member @{bg_handle} failed: {err}"),
                            evidence_event_ids: Vec::new(),
                            file_line_refs: Vec::new(),
                            used_steps: 0,
                            used_tokens: 0,
                            serialized_due_to_429: false,
                            aborted: true,
                            subagent_id: Some(bg_id.clone()),
                            effective_model_tier: req.model_tier,
                            frontier_slot_busy: false,
                            branch_group_id: req.branch_group_id.clone(),
                        };
                        finish_guard.settle(SubagentStatus::Failed, Some(salvaged));
                    }
                }
            });
            return Ok(subagent_id);
        }
        if ctx.read_only && req.strategy == SubagentStrategy::CompileExec {
            return Err(CoreError::SafetyViolation(
                "read-only context forbids compile_exec subagent".to_owned(),
            ));
        }
        let subagent_id = self.prepare_spawn_registration(&req)?;

        let delegate = self.clone();
        let bg_ctx = ctx.clone();
        let bg_id = subagent_id.clone();
        tokio::spawn(async move {
            let _ = delegate.run_spawn_with_id(bg_id, &bg_ctx, req).await;
        });

        Ok(subagent_id)
    }
}

pub(crate) fn fallback_tool_context_from_exec(ctx: &ExecutionContext) -> ToolContext {
    ToolContext {
        session_id: ctx.session_id.clone(),
        agent_id: ctx.agent_id.clone(),
        workspace_root: ctx.workspace_root.clone(),
        work_dir: ctx.work_dir.clone(),
        sandbox: ctx.sandbox.clone(),
        sandbox_handle: ctx.sandbox_handle.clone(),
        env: ctx.env.clone(),
        read_only: false,
        cancel: ctx.cancel_rx.clone(),
        tool_runner: None,
    }
}

pub(crate) fn _in_memory_bb_unused() -> InMemoryBlackboardStore {
    InMemoryBlackboardStore::new()
}
