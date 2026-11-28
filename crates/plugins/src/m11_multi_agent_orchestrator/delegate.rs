use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use qioqio_core::{
    AgentExecutor, AgentId, AgentTask, BudgetLimits, CoreError, CoreResult, DefaultSessionState,
    Durability, EventLog, EventPayload, ExecutionContext, ExecutorKind, ExecutorKindTag,
    ExecutorRegistry, HarnessEngine, HarnessPlugin, HookDecision, InMemoryBlackboardStore,
    InMemoryEventLog, ModelHookContext, PluginContext, PluginManager, PluginMetadata,
    RunTermination, SessionId, SessionState, TaskId, ToolCallNext, ToolCallSpec, ToolContext,
    ToolOutput,
};
use qioqio_llm::{RateLimitTracker, is_rate_limit_error};
use qioqio_tools::{
    DEFAULT_SUBAGENT_MAX_STEPS, DEFAULT_SUBAGENT_TOKEN_BUDGET_PCT, MAX_SUBAGENT_MAX_STEPS,
    MAX_SUBAGENT_TOKEN_BUDGET_PCT, SubagentDelegate, SubagentOutcome, SubagentRequest,
    SubagentStrategy,
};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};

use crate::m08_clean_critic::CitationVerifier;

use super::types::{MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, PLUGIN_ID};

pub(crate) fn static_search_allowed_tools() -> BTreeSet<String> {
    [
        "read",
        "audited_rg",
        "ast_grep_wrapper",
        "bb_read",
        "bb_list",
        "tool_search",
        "list_available_executors",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub(crate) fn compile_exec_allowed_tools() -> BTreeSet<String> {
    let mut set = static_search_allowed_tools();
    for t in [
        "write",
        "hashline_edit",
        "apply_patch",
        "bash_pty",
        "mux_session",
        "deterministic_verify",
        "bb_write",
        "bb_claim",
        "bb_release",
    ] {
        set.insert(t.to_owned());
    }
    set
}

pub(crate) struct SubagentScopePlugin {
    meta: PluginMetadata,
    strategy: SubagentStrategy,
    allowed: BTreeSet<String>,
}

impl SubagentScopePlugin {
    pub(crate) fn new(strategy: SubagentStrategy) -> Self {
        let allowed = match strategy {
            SubagentStrategy::StaticSearch => static_search_allowed_tools(),
            SubagentStrategy::CompileExec => compile_exec_allowed_tools(),
        };
        Self {
            meta: PluginMetadata {
                id: "m11_subagent_scope".to_owned(),
                name: "subagent_scope".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Substrate,
                description: "Enforces orthogonal StaticSearch vs CompileExec tool masking and fail-closed blocking inside isolated subagents.".to_owned(),
            },
            strategy,
            allowed,
        }
    }
}

#[async_trait]
impl HarnessPlugin for SubagentScopePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        let mask = match model_ctx.visible_tool_mask.take() {
            Some(existing) => existing.intersection(&self.allowed).cloned().collect(),
            None => self.allowed.clone(),
        };
        *model_ctx.visible_tool_mask = Some(mask);
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if call.name == "spawn_subagent" || call.name == "orchestrate_team" {
            return Err(CoreError::SafetyViolation(format!(
                "subagent recursion blocked: tool '{}' is forbidden inside subagent",
                call.name
            )));
        }
        if !self.allowed.contains(&call.name) {
            return Err(CoreError::SafetyViolation(format!(
                "subagent strategy {:?} forbids tool '{}'",
                self.strategy, call.name
            )));
        }
        next.call(call).await
    }
}

#[derive(Clone)]
pub(crate) struct ConcurrencyGate {
    tracker: Arc<RateLimitTracker>,
    threshold: u32,
    parallel_sem: Arc<Semaphore>,
    serial_mutex: Arc<AsyncMutex<()>>,
}

impl ConcurrencyGate {
    pub(crate) fn new(
        tracker: Arc<RateLimitTracker>,
        threshold: u32,
        max_concurrent: usize,
    ) -> Self {
        Self {
            tracker,
            threshold,
            parallel_sem: Arc::new(Semaphore::new(max_concurrent.max(1))),
            serial_mutex: Arc::new(AsyncMutex::new(())),
        }
    }

    pub(crate) fn tracker(&self) -> &Arc<RateLimitTracker> {
        &self.tracker
    }

    pub(crate) async fn run_gated<F, Fut, T>(&self, fut_fn: F) -> CoreResult<(T, bool)>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = CoreResult<T>>,
    {
        let mut serialized = false;
        let _serial_guard: Option<tokio::sync::MutexGuard<'_, ()>>;
        let _sem_permit: OwnedSemaphorePermit;

        if self.tracker.is_rate_limited(self.threshold) {
            serialized = true;
            _serial_guard = Some(self.serial_mutex.lock().await);
            _sem_permit = Arc::clone(&self.parallel_sem)
                .acquire_owned()
                .await
                .map_err(|_| CoreError::plugin(PLUGIN_ID, "concurrency semaphore closed"))?;
        } else {
            _sem_permit = Arc::clone(&self.parallel_sem)
                .acquire_owned()
                .await
                .map_err(|_| CoreError::plugin(PLUGIN_ID, "concurrency semaphore closed"))?;
            if self.tracker.is_rate_limited(self.threshold) {
                serialized = true;
                _serial_guard = Some(self.serial_mutex.lock().await);
            } else {
                _serial_guard = None;
            }
        }

        let res = fut_fn().await;
        if let Err(ref err) = res
            && is_rate_limit_error(err)
        {
            self.tracker.observe_429();
        }
        res.map(|v| (v, serialized))
    }
}

#[derive(Clone)]
pub struct OrchestratorSubagentDelegate {
    config: MultiAgentOrchestratorConfig,
    executor_registry: Arc<ExecutorRegistry>,
    fallback_blackboard: Arc<dyn qioqio_core::BlackboardStore>,
    options: OrchestratorRuntimeOptions,
    gate: ConcurrencyGate,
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
        );
        Self {
            config,
            executor_registry,
            fallback_blackboard,
            options,
            gate,
        }
    }

    pub(crate) fn gate(&self) -> &ConcurrencyGate {
        &self.gate
    }

    async fn compute_subagent_budget(&self, req: &SubagentRequest) -> BudgetLimits {
        let max_steps = usize::try_from(
            req.max_steps
                .unwrap_or(DEFAULT_SUBAGENT_MAX_STEPS)
                .clamp(1, MAX_SUBAGENT_MAX_STEPS),
        )
        .unwrap_or(12);
        let pct = req
            .token_budget_pct
            .unwrap_or(DEFAULT_SUBAGENT_TOKEN_BUDGET_PCT)
            .clamp(1, MAX_SUBAGENT_TOKEN_BUDGET_PCT);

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

        let max_tokens = if remaining_pool == 0 {
            0
        } else {
            let scaled = (u128::from(remaining_pool) * u128::from(pct)) / 100;
            u64::try_from(scaled).unwrap_or(u64::MAX).max(1)
        };
        let max_wall_secs = self
            .options
            .default_hypothesis_timeout_secs
            .min(self.config.default_budget.max_wall_secs.max(1));

        BudgetLimits {
            max_steps,
            max_tokens,
            max_wall_secs,
        }
    }

    fn build_scoped_prompt(req: &SubagentRequest) -> String {
        let mut parts = vec![req.task.clone()];
        if !req.target_files.is_empty() {
            parts.push(format!("Target files: {}", req.target_files.join(", ")));
        }
        if let Some(notes) = &req.context_notes {
            parts.push(format!("Context notes:\n{notes}"));
        }
        parts.push(format!(
            "Strategy constraint: {:?} (cite file:line references for all claims).",
            req.strategy
        ));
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
        ctx: &ToolContext,
        req: &SubagentRequest,
        sub_budget: BudgetLimits,
    ) -> CoreResult<SubagentOutcome> {
        let Some(rt) = &self.options.native_runtime else {
            return Err(CoreError::plugin(
                PLUGIN_ID,
                "native_runtime not configured and no native AgentExecutor registered",
            ));
        };

        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session_id = SessionId::new();
        let sub_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            session_id.clone(),
            Arc::clone(&log),
            sub_budget,
            Vec::new(),
        ));
        let pm = Arc::new(PluginManager::new(1));
        for base in &rt.base_plugins {
            if base.metadata().id != PLUGIN_ID {
                let mut tmp_reg = qioqio_core::ToolRegistry::new();
                let _ = pm.mount(Arc::clone(base), &mut tmp_reg);
            }
        }
        {
            let mut scope_reg = qioqio_core::ToolRegistry::new();
            pm.mount(
                Arc::new(SubagentScopePlugin::new(req.strategy)),
                &mut scope_reg,
            )?;
        }

        let exec_ctx = ExecutionContext {
            session_id,
            agent_id: AgentId::from_string(format!(
                "subagent-{}",
                req.roster_role.as_deref().unwrap_or("worker")
            )),
            workspace_root: ctx.workspace_root.clone(),
            work_dir: ctx.work_dir.clone(),
            session: sub_session,
            event_log: Arc::clone(&log),
            blackboard: Arc::clone(&self.fallback_blackboard),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            plugin_manager: Some(Arc::clone(&pm)),
            tool_registry: Some(Arc::clone(&rt.tool_registry)),
            blackboard_path: None,
            env: ctx.env.clone(),
            cancel_rx: ctx.cancel.clone(),
        };

        let task = AgentTask {
            task_id: TaskId::new(),
            prompt: Self::build_scoped_prompt(req),
            role: req
                .roster_role
                .clone()
                .unwrap_or_else(|| "subagent".to_owned()),
            static_system_prefix: self.config.default_static_prefix.clone(),
            model: self.config.default_model.clone(),
            budget: sub_budget,
            metadata: BTreeMap::new(),
        };

        let engine = HarnessEngine::with_default_dispatcher(
            Arc::clone(&rt.llm),
            pm,
            Arc::clone(&rt.tool_registry),
        )
        .with_config(rt.engine_config.clone());

        let timeout = Duration::from_secs(sub_budget.max_wall_secs.max(1));
        let mut cancel_rx = ctx.cancel.clone();

        let run_res = tokio::select! {
            biased;
            _ = async {
                if let Some(ref mut rx) = cancel_rx {
                    if *rx.borrow() {
                        return;
                    }
                    let _ = rx.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                return Ok(SubagentOutcome {
                    summary: "Subagent cancelled by parent/global cancellation signal.".to_owned(),
                    evidence_event_ids: Vec::new(),
                    file_line_refs: Vec::new(),
                    used_steps: 0,
                    used_tokens: 0,
                    serialized_due_to_429: false,
                    aborted: true,
                });
            }
            _ = tokio::time::sleep(timeout) => {
                return Ok(SubagentOutcome {
                    summary: format!("Subagent hypothesis timed out after {}s.", sub_budget.max_wall_secs),
                    evidence_event_ids: collect_evidence_ids(&log).await,
                    file_line_refs: Vec::new(),
                    used_steps: 0,
                    used_tokens: 0,
                    serialized_due_to_429: false,
                    aborted: true,
                });
            }
            res = engine.run(task, &exec_ctx) => res,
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
                let file_line_refs = CitationVerifier::extract_citations(&outcome.final_output)
                    .into_iter()
                    .map(|c| c.raw)
                    .collect();
                let aborted = matches!(
                    outcome.termination,
                    RunTermination::Cancelled | RunTermination::BudgetExceeded { .. }
                );
                Ok(SubagentOutcome {
                    summary: outcome.final_output,
                    evidence_event_ids,
                    file_line_refs,
                    used_steps: u32::try_from(outcome.steps).unwrap_or(u32::MAX),
                    used_tokens: outcome.usage.total_tokens(),
                    serialized_due_to_429: false,
                    aborted,
                })
            }
            Err(CoreError::Cancelled) => Ok(SubagentOutcome {
                summary: "Subagent cancelled.".to_owned(),
                evidence_event_ids: collect_evidence_ids(&log).await,
                file_line_refs: Vec::new(),
                used_steps: 0,
                used_tokens: 0,
                serialized_due_to_429: false,
                aborted: true,
            }),
            Err(err) => Err(err),
        }
    }

    async fn run_registered_executor(
        &self,
        executor: Arc<dyn AgentExecutor>,
        ctx: &ToolContext,
        req: &SubagentRequest,
        sub_budget: BudgetLimits,
    ) -> CoreResult<SubagentOutcome> {
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session_id = SessionId::new();
        let sub_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            session_id.clone(),
            Arc::clone(&log),
            sub_budget,
            Vec::new(),
        ));
        let exec_ctx = ExecutionContext {
            session_id,
            agent_id: AgentId::from_string(format!(
                "subagent-{}",
                req.roster_role.as_deref().unwrap_or(executor.id())
            )),
            workspace_root: ctx.workspace_root.clone(),
            work_dir: ctx.work_dir.clone(),
            session: sub_session,
            event_log: Arc::clone(&log),
            blackboard: Arc::clone(&self.fallback_blackboard),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: ctx.env.clone(),
            cancel_rx: ctx.cancel.clone(),
        };
        let task = AgentTask {
            task_id: TaskId::new(),
            prompt: Self::build_scoped_prompt(req),
            role: req
                .roster_role
                .clone()
                .unwrap_or_else(|| "subagent".to_owned()),
            static_system_prefix: self.config.default_static_prefix.clone(),
            model: self.config.default_model.clone(),
            budget: sub_budget,
            metadata: BTreeMap::new(),
        };

        let timeout = Duration::from_secs(sub_budget.max_wall_secs.max(1));
        let mut cancel_rx = ctx.cancel.clone();
        let out = tokio::select! {
            biased;
            _ = async {
                if let Some(ref mut rx) = cancel_rx {
                    if *rx.borrow() {
                        return;
                    }
                    let _ = rx.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                return Ok(SubagentOutcome {
                    summary: "Subagent cancelled.".to_owned(),
                    evidence_event_ids: Vec::new(),
                    file_line_refs: Vec::new(),
                    used_steps: 0,
                    used_tokens: 0,
                    serialized_due_to_429: false,
                    aborted: true,
                });
            }
            _ = tokio::time::sleep(timeout) => {
                return Ok(SubagentOutcome {
                    summary: format!("Subagent executor '{}' timed out after {}s.", executor.id(), sub_budget.max_wall_secs),
                    evidence_event_ids: Vec::new(),
                    file_line_refs: Vec::new(),
                    used_steps: 0,
                    used_tokens: 0,
                    serialized_due_to_429: false,
                    aborted: true,
                });
            }
            res = executor.execute(task, &exec_ctx) => res?,
        };

        let mut evidence_event_ids = collect_evidence_ids(&log).await;
        if let Some(head) = &out.head_event_id {
            evidence_event_ids.push(head.to_string());
        }
        let file_line_refs = CitationVerifier::extract_citations(&out.final_output)
            .into_iter()
            .map(|c| c.raw)
            .collect();
        let aborted = matches!(
            out.termination,
            RunTermination::Cancelled | RunTermination::BudgetExceeded { .. }
        );
        Ok(SubagentOutcome {
            summary: out.final_output,
            evidence_event_ids,
            file_line_refs,
            used_steps: u32::try_from(out.steps).unwrap_or(u32::MAX),
            used_tokens: out.usage.total_tokens(),
            serialized_due_to_429: false,
            aborted,
        })
    }
}

async fn collect_evidence_ids(log: &Arc<dyn EventLog>) -> Vec<String> {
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

#[async_trait]
impl SubagentDelegate for OrchestratorSubagentDelegate {
    async fn spawn(&self, ctx: &ToolContext, req: SubagentRequest) -> CoreResult<SubagentOutcome> {
        if ctx.is_cancelled() {
            return Ok(SubagentOutcome {
                summary: "Subagent cancelled before start.".to_owned(),
                evidence_event_ids: Vec::new(),
                file_line_refs: Vec::new(),
                used_steps: 0,
                used_tokens: 0,
                serialized_due_to_429: false,
                aborted: true,
            });
        }
        if ctx.read_only && req.strategy == SubagentStrategy::CompileExec {
            return Err(CoreError::SafetyViolation(
                "read-only context forbids compile_exec subagent".to_owned(),
            ));
        }

        let sub_budget = self.compute_subagent_budget(&req).await;
        let executor_key = req.executor.trim().to_owned();

        let (mut outcome, serialized) = self
            .gate
            .run_gated(|| async {
                if let Some(adapter_name) = executor_key.strip_prefix("acp:") {
                    if let Some(acp) = &self.options.acp_delegate {
                        return acp.spawn_acp(adapter_name, ctx, req.clone()).await;
                    }
                    if let Some(exec) = self.find_executor_for_target(&executor_key) {
                        return self
                            .run_registered_executor(exec, ctx, &req, sub_budget)
                            .await;
                    }
                    return Err(CoreError::NotFound(format!(
                        "ACP subagent adapter '{adapter_name}' not found"
                    )));
                }

                if executor_key == "native" {
                    if self.options.native_runtime.is_some() {
                        return self.run_native_engine(ctx, &req, sub_budget).await;
                    }
                    if let Some(exec) = self.find_executor_for_target("native") {
                        return self
                            .run_registered_executor(exec, ctx, &req, sub_budget)
                            .await;
                    }
                    return Err(CoreError::NotFound(
                        "no native_runtime or native AgentExecutor registered".to_owned(),
                    ));
                }

                if let Some(exec) = self.find_executor_for_target(&executor_key) {
                    return self
                        .run_registered_executor(exec, ctx, &req, sub_budget)
                        .await;
                }

                Err(CoreError::NotFound(format!(
                    "subagent executor '{executor_key}' not found"
                )))
            })
            .await?;

        outcome.serialized_due_to_429 |= serialized;
        Ok(outcome)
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
