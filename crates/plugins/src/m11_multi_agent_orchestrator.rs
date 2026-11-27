use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use qioqio_core::{
    AgentCapabilities, AgentExecutor, AgentId, AgentRunOutcome, AgentTask, BlackboardEntry,
    BlackboardEntryKind, BlackboardLayer, BlackboardOp, BlackboardQuery, BlackboardStore,
    BudgetLimits, CapabilityFilter, ChatMessage, CoreError, CoreResult, DefaultSessionState,
    Durability, EventEnvelope, EventLog, EventPayload, ExecutionContext, ExecutorKind,
    ExecutorKindTag, ExecutorRegistry, HarnessPlugin, HookDecision, InMemoryBlackboardStore,
    InMemoryEventLog, IntentClaim, ModelHookContext, PluginContext, PluginMetadata,
    RunTermination, SessionState, TaskId, TokenUsage, Tool, ToolCallNext, ToolCallSpec,
    ToolContext, ToolOutput, ToolSpec,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinSet;

pub const PLUGIN_ID: &str = "m11_multi_agent_orchestrator";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "topology", rename_all = "snake_case")]
pub enum OrchestrationTopology {
    Single,
    OrchestratorWorker,
    BlackboardSwarm,
    GroupDebate { max_rounds: u8 },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityFilterSnapshot {
    pub requires_mcp: Option<bool>,
    pub requires_streaming: Option<bool>,
    pub requires_blackboard: Option<bool>,
    pub required_role: Option<String>,
    pub required_tool: Option<String>,
}

impl From<&CapabilityFilterSnapshot> for CapabilityFilter {
    fn from(snap: &CapabilityFilterSnapshot) -> Self {
        Self {
            requires_mcp: snap.requires_mcp,
            requires_streaming: snap.requires_streaming,
            requires_blackboard: snap.requires_blackboard,
            required_role: snap.required_role.clone(),
            required_tool: snap.required_tool.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubtaskSpec {
    pub key: String,
    pub prompt: String,
    pub role: String,
    pub preferred_kind: Option<ExecutorKindTag>,
    #[serde(default)]
    pub capability_filter: CapabilityFilterSnapshot,
    #[serde(default = "default_claim_lease_secs")]
    pub claim_lease_secs: u64,
}

fn default_claim_lease_secs() -> u64 {
    120
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrchestrationRequest {
    pub goal: String,
    pub topology: Option<OrchestrationTopology>,
    #[serde(default)]
    pub subtasks: Vec<SubtaskSpec>,
    pub verifiability: f64,
    pub parallelizability: f64,
    pub write_coupling: f64,
    pub side_effect_risk: f64,
    #[serde(default)]
    pub needs_debate: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerOutcomeRecord {
    pub subtask_key: String,
    pub executor_id: String,
    pub executor_kind: ExecutorKind,
    pub outcome: AgentRunOutcome,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrchestrationResult {
    pub selected_topology: OrchestrationTopology,
    pub rounds_executed: u8,
    pub worker_outcomes: Vec<WorkerOutcomeRecord>,
    pub final_summary: String,
    pub minority_dissents: Vec<String>,
    pub total_usage: TokenUsage,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MultiAgentOrchestratorConfig {
    pub default_model: String,
    pub default_static_prefix: String,
    pub default_budget: BudgetLimits,
    pub multi_agent_projection: bool,
    pub projection_top_k: usize,
    pub default_lease_secs: u64,
}

impl Default for MultiAgentOrchestratorConfig {
    fn default() -> Self {
        Self {
            default_model: "default".to_owned(),
            default_static_prefix: "You are a collaborative engineering agent.".to_owned(),
            default_budget: BudgetLimits::default(),
            multi_agent_projection: false,
            projection_top_k: 10,
            default_lease_secs: 120,
        }
    }
}

pub struct MultiAgentOrchestratorPlugin {
    meta: PluginMetadata,
    config: MultiAgentOrchestratorConfig,
    executor_registry: Arc<ExecutorRegistry>,
    fallback_blackboard: Arc<dyn BlackboardStore>,
    event_emit_lock: Arc<AsyncMutex<()>>,
}

impl MultiAgentOrchestratorPlugin {
    pub fn new(
        config: MultiAgentOrchestratorConfig,
        executor_registry: Arc<ExecutorRegistry>,
        fallback_blackboard: Option<Arc<dyn BlackboardStore>>,
    ) -> Self {
        Self {
            meta: PluginMetadata {
                id: PLUGIN_ID.to_owned(),
                name: "multi_agent_orchestrator".to_owned(),
                version: "0.1.0".to_owned(),
                durability: Durability::Capability,
                description: "Adaptive topology orchestrator (Single, OrchestratorWorker, BlackboardSwarm, <=2-round anonymous GroupDebate) scheduling heterogeneous Native/ACP/CLI executors.".to_owned(),
            },
            config,
            executor_registry,
            fallback_blackboard: fallback_blackboard
                .unwrap_or_else(|| Arc::new(InMemoryBlackboardStore::new())),
            event_emit_lock: Arc::new(AsyncMutex::new(())),
        }
    }

    pub fn config(&self) -> &MultiAgentOrchestratorConfig {
        &self.config
    }

    pub fn select_topology(&self, req: &OrchestrationRequest) -> OrchestrationTopology {
        if let Some(explicit) = req.topology {
            return match explicit {
                OrchestrationTopology::GroupDebate { max_rounds } => {
                    OrchestrationTopology::GroupDebate {
                        max_rounds: max_rounds.clamp(1, 2),
                    }
                }
                other => other,
            };
        }

        let eligible = self.executor_registry.list();
        if eligible.len() <= 1 {
            return OrchestrationTopology::Single;
        }

        if req.needs_debate
            || (req.verifiability < 0.4 && req.side_effect_risk >= 0.6 && eligible.len() >= 2)
        {
            return OrchestrationTopology::GroupDebate { max_rounds: 2 };
        }

        let bb_capable = self
            .executor_registry
            .list_by_capability(&CapabilityFilter {
                requires_blackboard: Some(true),
                ..Default::default()
            })
            .len();

        if req.parallelizability >= 0.6 && req.write_coupling <= 0.4 && bb_capable >= 2 {
            return OrchestrationTopology::BlackboardSwarm;
        }

        if req.parallelizability >= 0.5 || req.subtasks.len() >= 2 {
            return OrchestrationTopology::OrchestratorWorker;
        }

        OrchestrationTopology::Single
    }

    pub fn select_executor(
        &self,
        spec: &SubtaskSpec,
        exclude_ids: &BTreeSet<String>,
    ) -> Option<Arc<dyn AgentExecutor>> {
        let mut filter = CapabilityFilter::from(&spec.capability_filter);
        if filter.required_role.is_none() && !spec.role.is_empty() {
            filter.required_role = Some(spec.role.clone());
        }

        let mut candidates = self.executor_registry.list_by_capability(&filter);
        if candidates.is_empty() && filter.required_role.is_some() {
            filter.required_role = None;
            candidates = self.executor_registry.list_by_capability(&filter);
        }

        if let Some(kind_tag) = spec.preferred_kind {
            let kind_matches: Vec<Arc<dyn AgentExecutor>> = candidates
                .iter()
                .filter(|e| e.kind().tag() == kind_tag)
                .cloned()
                .collect();
            if !kind_matches.is_empty() {
                if let Some(fresh) = kind_matches
                    .iter()
                    .find(|e| !exclude_ids.contains(e.id()))
                {
                    return Some(Arc::clone(fresh));
                }
                return kind_matches.into_iter().next();
            }
            let by_kind = self.executor_registry.list_by_kind(kind_tag);
            if let Some(fresh) = by_kind.iter().find(|e| !exclude_ids.contains(e.id())) {
                return Some(Arc::clone(fresh));
            }
            if let Some(first) = by_kind.into_iter().next() {
                return Some(first);
            }
        }

        if let Some(fresh) = candidates.iter().find(|e| !exclude_ids.contains(e.id())) {
            return Some(Arc::clone(fresh));
        }
        candidates
            .into_iter()
            .next()
            .or_else(|| self.executor_registry.list().into_iter().next())
    }

    async fn emit_bb_event(
        event_emit_lock: &AsyncMutex<()>,
        ctx: &ExecutionContext,
        op: BlackboardOp,
        key: String,
        layer: BlackboardLayer,
        author: AgentId,
    ) {
        let _guard = event_emit_lock.lock().await;
        let _ = ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                author.clone(),
                ExecutorKind::Native,
                EventPayload::BlackboardMutation {
                    op,
                    key,
                    layer,
                    author,
                },
            ))
            .await;
    }

    pub async fn orchestrate(
        &self,
        req: OrchestrationRequest,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<OrchestrationResult> {
        let topology = self.select_topology(&req);

        match topology {
            OrchestrationTopology::Single => self.run_single(req, base_ctx).await,
            OrchestrationTopology::OrchestratorWorker => {
                self.run_orchestrator_worker(req, base_ctx).await
            }
            OrchestrationTopology::BlackboardSwarm => {
                self.run_blackboard_swarm(req, base_ctx).await
            }
            OrchestrationTopology::GroupDebate { max_rounds } => {
                self.run_group_debate(req, base_ctx, max_rounds.clamp(1, 2))
                    .await
            }
        }
    }

    fn make_task(&self, prompt: String, role: String) -> AgentTask {
        AgentTask {
            task_id: TaskId::new(),
            prompt,
            role,
            static_system_prefix: self.config.default_static_prefix.clone(),
            model: self.config.default_model.clone(),
            budget: self.config.default_budget,
            metadata: BTreeMap::new(),
        }
    }

    async fn run_single(
        &self,
        req: OrchestrationRequest,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<OrchestrationResult> {
        let spec = req.subtasks.first().cloned().unwrap_or(SubtaskSpec {
            key: "primary".to_owned(),
            prompt: req.goal.clone(),
            role: "dev".to_owned(),
            preferred_kind: Some(ExecutorKindTag::Native),
            capability_filter: CapabilityFilterSnapshot::default(),
            claim_lease_secs: self.config.default_lease_secs,
        });

        let executor = self.select_executor(&spec, &BTreeSet::new()).ok_or_else(|| {
            CoreError::plugin(PLUGIN_ID, "no registered AgentExecutor available")
        })?;
        let outcome = executor
            .execute(self.make_task(spec.prompt, spec.role), base_ctx)
            .await?;
        let total_usage = outcome.usage;
        let final_summary = outcome.final_output.clone();

        Ok(OrchestrationResult {
            selected_topology: OrchestrationTopology::Single,
            rounds_executed: 1,
            worker_outcomes: vec![WorkerOutcomeRecord {
                subtask_key: spec.key,
                executor_id: executor.id().to_owned(),
                executor_kind: executor.kind(),
                outcome,
            }],
            final_summary,
            minority_dissents: Vec::new(),
            total_usage,
        })
    }

    async fn run_orchestrator_worker(
        &self,
        req: OrchestrationRequest,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<OrchestrationResult> {
        let mut subtasks = req.subtasks.clone();
        if subtasks.is_empty() {
            let mut planner_spec = SubtaskSpec {
                key: "plan".to_owned(),
                prompt: format!(
                    "Decompose this goal into concise JSON subtasks [{{key, prompt, role}}], or return a single plan:\n{}",
                    req.goal
                ),
                role: "planner".to_owned(),
                preferred_kind: Some(ExecutorKindTag::Native),
                capability_filter: CapabilityFilterSnapshot {
                    required_role: Some("planner".to_owned()),
                    ..Default::default()
                },
                claim_lease_secs: self.config.default_lease_secs,
            };
            planner_spec.capability_filter.required_role = Some("planner".to_owned());
            if let Some(planner) = self.select_executor(&planner_spec, &BTreeSet::new()) {
                let plan_out = planner
                    .execute(
                        self.make_task(planner_spec.prompt, "planner".to_owned()),
                        base_ctx,
                    )
                    .await?;
                if let Ok(parsed) = serde_json::from_str::<Vec<SubtaskSpec>>(&plan_out.final_output)
                    && !parsed.is_empty()
                {
                    subtasks = parsed;
                }
            }
            if subtasks.is_empty() {
                subtasks.push(SubtaskSpec {
                    key: "worker_1".to_owned(),
                    prompt: req.goal.clone(),
                    role: "worker".to_owned(),
                    preferred_kind: None,
                    capability_filter: CapabilityFilterSnapshot::default(),
                    claim_lease_secs: self.config.default_lease_secs,
                });
            }
        }

        let worker_outcomes = self.execute_parallel_subtasks(subtasks, base_ctx).await?;
        let mut total_usage = TokenUsage::default();
        let mut summary_parts = Vec::new();
        for rec in &worker_outcomes {
            total_usage.accumulate(&rec.outcome.usage);
            summary_parts.push(format!(
                "[{} via {} ({})]: {}",
                rec.subtask_key, rec.executor_id, rec.executor_kind, rec.outcome.final_output
            ));
        }

        // Optional synthesis by reviewer/planner
        let synth_spec = SubtaskSpec {
            key: "synthesize".to_owned(),
            prompt: format!(
                "Synthesize worker findings for goal '{}':\n{}",
                req.goal,
                summary_parts.join("\n")
            ),
            role: "reviewer".to_owned(),
            preferred_kind: Some(ExecutorKindTag::Native),
            capability_filter: CapabilityFilterSnapshot {
                required_role: Some("reviewer".to_owned()),
                ..Default::default()
            },
            claim_lease_secs: self.config.default_lease_secs,
        };
        let final_summary = if let Some(reviewer) = self.select_executor(&synth_spec, &BTreeSet::new()) {
            if let Ok(synth_out) = reviewer
                .execute(
                    self.make_task(synth_spec.prompt, "reviewer".to_owned()),
                    base_ctx,
                )
                .await
            {
                total_usage.accumulate(&synth_out.usage);
                synth_out.final_output
            } else {
                summary_parts.join("\n")
            }
        } else {
            summary_parts.join("\n")
        };

        Ok(OrchestrationResult {
            selected_topology: OrchestrationTopology::OrchestratorWorker,
            rounds_executed: 1,
            worker_outcomes,
            final_summary,
            minority_dissents: Vec::new(),
            total_usage,
        })
    }

    async fn run_blackboard_swarm(
        &self,
        req: OrchestrationRequest,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<OrchestrationResult> {
        base_ctx
            .blackboard
            .write(BlackboardEntry::new(
                "swarm/goal",
                BlackboardLayer::Core,
                BlackboardEntryKind::Fact,
                json!(req.goal),
                base_ctx.agent_id.clone(),
            ))
            .await?;
        Self::emit_bb_event(
            &self.event_emit_lock,
            base_ctx,
            BlackboardOp::Write,
            "swarm/goal".to_owned(),
            BlackboardLayer::Core,
            base_ctx.agent_id.clone(),
        )
        .await;

        let subtasks = if req.subtasks.is_empty() {
            let executors = self.executor_registry.list();
            executors
                .into_iter()
                .enumerate()
                .map(|(idx, exec)| SubtaskSpec {
                    key: format!("swarm_{idx}"),
                    prompt: req.goal.clone(),
                    role: "worker".to_owned(),
                    preferred_kind: Some(exec.kind().tag()),
                    capability_filter: CapabilityFilterSnapshot::default(),
                    claim_lease_secs: self.config.default_lease_secs,
                })
                .collect()
        } else {
            req.subtasks
        };

        for spec in &subtasks {
            let item_key = format!("swarm/task/{}", spec.key);
            base_ctx
                .blackboard
                .write(BlackboardEntry::new(
                    item_key.clone(),
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Hint,
                    json!(spec.prompt),
                    base_ctx.agent_id.clone(),
                ))
                .await?;
            Self::emit_bb_event(
                &self.event_emit_lock,
                base_ctx,
                BlackboardOp::Write,
                item_key,
                BlackboardLayer::Working,
                base_ctx.agent_id.clone(),
            )
            .await;
        }

        let worker_outcomes = self.execute_parallel_subtasks(subtasks, base_ctx).await?;
        let mut total_usage = TokenUsage::default();
        let mut parts = Vec::new();
        for rec in &worker_outcomes {
            total_usage.accumulate(&rec.outcome.usage);
            parts.push(format!(
                "[{} / {}]: {}",
                rec.subtask_key, rec.executor_id, rec.outcome.final_output
            ));
        }

        Ok(OrchestrationResult {
            selected_topology: OrchestrationTopology::BlackboardSwarm,
            rounds_executed: 1,
            worker_outcomes,
            final_summary: parts.join("\n"),
            minority_dissents: Vec::new(),
            total_usage,
        })
    }

    async fn execute_parallel_subtasks(
        &self,
        subtasks: Vec<SubtaskSpec>,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<Vec<WorkerOutcomeRecord>> {
        let mut used_ids = BTreeSet::new();
        let mut assignments = Vec::with_capacity(subtasks.len());
        for spec in subtasks {
            let executor = self.select_executor(&spec, &used_ids).ok_or_else(|| {
                CoreError::plugin(
                    PLUGIN_ID,
                    format!("no executor available for subtask '{}'", spec.key),
                )
            })?;
            used_ids.insert(executor.id().to_owned());
            assignments.push((spec, executor));
        }

        let mut join_set = JoinSet::new();
        for (spec, executor) in assignments {
            let mut worker_ctx = base_ctx.clone();
            let worker_agent = AgentId::from_string(format!("worker-{}", spec.key));
            worker_ctx.agent_id = worker_agent.clone();
            let task = self.make_task(spec.prompt.clone(), spec.role.clone());
            let event_lock = Arc::clone(&self.event_emit_lock);

            join_set.spawn(async move {
                let lock_key = format!("task:{}", spec.key);
                let claim = IntentClaim::new(
                    lock_key.clone(),
                    worker_agent.clone(),
                    spec.claim_lease_secs,
                    Some(format!("executor={}", executor.id())),
                );
                let claimed = worker_ctx.blackboard.claim_intent(claim).await?;
                if !claimed {
                    return Err(CoreError::Conflict(format!(
                        "intent lock '{lock_key}' already held"
                    )));
                }
                Self::emit_bb_event(
                    &event_lock,
                    &worker_ctx,
                    BlackboardOp::ClaimIntent,
                    lock_key.clone(),
                    BlackboardLayer::Working,
                    worker_agent.clone(),
                )
                .await;

                let exec_res = executor.execute(task, &worker_ctx).await;

                if let Ok(ref out) = exec_res {
                    let finding_key = format!("finding/{}", spec.key);
                    let _ = worker_ctx
                        .blackboard
                        .write(BlackboardEntry::new(
                            finding_key.clone(),
                            BlackboardLayer::Working,
                            BlackboardEntryKind::Finding,
                            json!({
                                "executor_id": executor.id(),
                                "executor_kind": executor.kind(),
                                "verified": out.verified,
                                "output": out.final_output,
                            }),
                            worker_agent.clone(),
                        ))
                        .await;
                    Self::emit_bb_event(
                        &event_lock,
                        &worker_ctx,
                        BlackboardOp::Write,
                        finding_key,
                        BlackboardLayer::Working,
                        worker_agent.clone(),
                    )
                    .await;
                }

                let _ = worker_ctx
                    .blackboard
                    .release_intent(&lock_key, &worker_agent)
                    .await;
                Self::emit_bb_event(
                    &event_lock,
                    &worker_ctx,
                    BlackboardOp::ReleaseIntent,
                    lock_key,
                    BlackboardLayer::Working,
                    worker_agent,
                )
                .await;

                let outcome = exec_res?;
                Ok(WorkerOutcomeRecord {
                    subtask_key: spec.key,
                    executor_id: executor.id().to_owned(),
                    executor_kind: executor.kind(),
                    outcome,
                })
            });
        }

        let mut records = Vec::new();
        while let Some(res) = join_set.join_next().await {
            let record = res.map_err(|e| CoreError::plugin(PLUGIN_ID, format!("worker panicked: {e}")))??;
            records.push(record);
        }
        records.sort_by(|a, b| a.subtask_key.cmp(&b.subtask_key));
        Ok(records)
    }

    async fn run_group_debate(
        &self,
        req: OrchestrationRequest,
        base_ctx: &ExecutionContext,
        max_rounds: u8,
    ) -> CoreResult<OrchestrationResult> {
        let rounds = max_rounds.clamp(1, 2);
        let executors = self.executor_registry.list();
        if executors.len() < 2 {
            return self.run_single(req, base_ctx).await;
        }

        // Round 1: independent positions
        let mut round1_outcomes = Vec::with_capacity(executors.len());
        let mut total_usage = TokenUsage::default();
        let mut join_set = JoinSet::new();

        for (idx, exec) in executors.iter().enumerate() {
            let exec = Arc::clone(exec);
            let mut ctx = base_ctx.clone();
            ctx.agent_id = AgentId::from_string(format!("debater-{}", idx + 1));
            let task = self.make_task(
                format!(
                    "Debate Round 1 (independent assessment). State your clear position, key risks, and verdict (APPROVE or REJECT) for:\n{}",
                    req.goal
                ),
                "reviewer".to_owned(),
            );
            join_set.spawn(async move {
                let out = exec.execute(task, &ctx).await?;
                Ok::<_, CoreError>((idx, exec.id().to_owned(), exec.kind(), out))
            });
        }

        while let Some(res) = join_set.join_next().await {
            let item = res.map_err(|e| CoreError::plugin(PLUGIN_ID, format!("debater panicked: {e}")))??;
            round1_outcomes.push(item);
        }
        round1_outcomes.sort_by_key(|(idx, _, _, _)| *idx);

        let mut strip_tokens: Vec<String> = Vec::new();
        for (_, eid, kind, _) in &round1_outcomes {
            strip_tokens.push(eid.clone());
            strip_tokens.push(kind.to_string());
        }
        for idx in 0..round1_outcomes.len() {
            strip_tokens.push(format!("debater-{}", idx + 1));
        }

        let mut raw_positions = Vec::with_capacity(round1_outcomes.len());
        let mut worker_outcomes = Vec::new();
        for (idx, eid, kind, out) in round1_outcomes {
            total_usage.accumulate(&out.usage);
            raw_positions.push((format!("Participant {}", idx + 1), out.final_output.clone()));
            worker_outcomes.push(WorkerOutcomeRecord {
                subtask_key: format!("round1_p{}", idx + 1),
                executor_id: eid,
                executor_kind: kind,
                outcome: out,
            });
        }

        let anonymized_r1 = anonymize_debate_positions(&raw_positions, &strip_tokens);

        let final_positions: Vec<(String, String)> = if rounds >= 2 {
            let digest = anonymized_r1
                .iter()
                .map(|(label, text)| format!("### {label}\n{text}"))
                .collect::<Vec<_>>()
                .join("\n\n");

            let mut r2_set = JoinSet::new();
            for (idx, exec) in executors.iter().enumerate() {
                let exec = Arc::clone(exec);
                let mut ctx = base_ctx.clone();
                ctx.agent_id = AgentId::from_string(format!("debater-{}", idx + 1));
                let task = self.make_task(
                    format!(
                        "Debate Round 2 (Final). Review these anonymized peer positions for '{}', refine or defend your stance, and end with APPROVE or REJECT:\n\n{}",
                        req.goal, digest
                    ),
                    "reviewer".to_owned(),
                );
                r2_set.spawn(async move {
                    let out = exec.execute(task, &ctx).await?;
                    Ok::<_, CoreError>((idx, exec.id().to_owned(), exec.kind(), out))
                });
            }

            let mut r2_items = Vec::new();
            while let Some(res) = r2_set.join_next().await {
                let item =
                    res.map_err(|e| CoreError::plugin(PLUGIN_ID, format!("debater panicked: {e}")))??;
                r2_items.push(item);
            }
            r2_items.sort_by_key(|(idx, _, _, _)| *idx);

            let mut r2_positions = Vec::new();
            for (idx, eid, kind, out) in r2_items {
                total_usage.accumulate(&out.usage);
                let clean = anonymize_text(&out.final_output, &strip_tokens);
                r2_positions.push((format!("Participant {}", idx + 1), clean));
                worker_outcomes.push(WorkerOutcomeRecord {
                    subtask_key: format!("round2_p{}", idx + 1),
                    executor_id: eid,
                    executor_kind: kind,
                    outcome: out,
                });
            }
            r2_positions
        } else {
            anonymized_r1
        };

        // Determine majority vs minority dissent
        let mut approve_labels = Vec::new();
        let mut reject_labels = Vec::new();
        for (label, text) in &final_positions {
            let upper = text.to_uppercase();
            if upper.contains("REJECT") || upper.contains("DISSENT") || upper.contains("FAIL") {
                reject_labels.push((label.clone(), text.clone()));
            } else {
                approve_labels.push((label.clone(), text.clone()));
            }
        }

        let majority_is_approve = approve_labels.len() >= reject_labels.len();
        let minority = if majority_is_approve {
            &reject_labels
        } else {
            &approve_labels
        };

        let mut minority_dissents: Vec<String> = minority
            .iter()
            .map(|(label, text)| format!("{label}: {text}"))
            .collect();

        // Also preserve explicit dissent sections even when verdict agrees
        for (label, text) in &final_positions {
            if text.to_lowercase().contains("dissent:")
                && !minority.iter().any(|(l, _)| l == label)
            {
                minority_dissents.push(format!("{label}: {text}"));
            }
        }

        if !minority_dissents.is_empty() {
            base_ctx
                .blackboard
                .write(BlackboardEntry::new(
                    "debate/minority_dissent",
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Finding,
                    json!(minority_dissents),
                    base_ctx.agent_id.clone(),
                ))
                .await?;
            Self::emit_bb_event(
                &self.event_emit_lock,
                base_ctx,
                BlackboardOp::Write,
                "debate/minority_dissent".to_owned(),
                BlackboardLayer::Working,
                base_ctx.agent_id.clone(),
            )
            .await;
        }

        let final_summary = format!(
            "GroupDebate ({rounds} round(s), {} participants): majority={} ({} approve / {} reject), minority_dissents={}",
            final_positions.len(),
            if majority_is_approve { "APPROVE" } else { "REJECT" },
            approve_labels.len(),
            reject_labels.len(),
            minority_dissents.len(),
        );

        Ok(OrchestrationResult {
            selected_topology: OrchestrationTopology::GroupDebate { max_rounds: rounds },
            rounds_executed: rounds,
            worker_outcomes,
            final_summary,
            minority_dissents,
            total_usage,
        })
    }
}

pub fn anonymize_text(raw: &str, extra_tokens: &[String]) -> String {
    let mut out = raw.to_owned();
    let mut tokens: Vec<String> = extra_tokens.to_vec();
    for builtin in [
        "claude",
        "anthropic",
        "openai",
        "codex",
        "gemini",
        "deepseek",
        "pi-agent",
        "pi-acp",
        "opencode",
    ] {
        tokens.push(builtin.to_owned());
    }
    tokens.sort_by_key(|t| std::cmp::Reverse(t.len()));
    tokens.dedup();
    for tok in tokens {
        if tok.trim().is_empty() {
            continue;
        }
        if let Ok(re) = Regex::new(&format!("(?i){}", regex::escape(&tok))) {
            out = re.replace_all(&out, "[REDACTED_IDENTITY]").into_owned();
        }
    }
    out
}

pub fn anonymize_debate_positions(
    positions: &[(String, String)],
    extra_tokens: &[String],
) -> Vec<(String, String)> {
    positions
        .iter()
        .enumerate()
        .map(|(idx, (_orig_label, text))| {
            (
                format!("Participant {}", idx + 1),
                anonymize_text(text, extra_tokens),
            )
        })
        .collect()
}

#[async_trait]
impl HarnessPlugin for MultiAgentOrchestratorPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    fn tools(&self) -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(OrchestrateTeamTool {
                config: self.config.clone(),
                executor_registry: Arc::clone(&self.executor_registry),
                fallback_blackboard: Arc::clone(&self.fallback_blackboard),
            }),
            Arc::new(ListAvailableExecutorsTool {
                executor_registry: Arc::clone(&self.executor_registry),
            }),
        ]
    }

    async fn before_model(
        &self,
        ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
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
            lines.push(format!("- {}: {}", e.key, e.value));
        }
        model_ctx
            .messages
            .insert(0, ChatMessage::system(lines.join("\n")));
        Ok(HookDecision::Continue)
    }

    async fn wrap_tool_call<'a>(
        &self,
        ctx: &PluginContext,
        tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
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

struct OrchestrateTeamTool {
    config: MultiAgentOrchestratorConfig,
    executor_registry: Arc<ExecutorRegistry>,
    fallback_blackboard: Arc<dyn BlackboardStore>,
}

#[async_trait]
impl Tool for OrchestrateTeamTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert(
            "properties".to_owned(),
            json!({
                "goal": {"type": "string"},
                "topology": {},
                "subtasks": {"type": "array"},
                "verifiability": {"type": "number"},
                "parallelizability": {"type": "number"},
                "write_coupling": {"type": "number"},
                "side_effect_risk": {"type": "number"},
                "needs_debate": {"type": "boolean"}
            }),
        );
        s.insert("required".to_owned(), json!(["goal"]));
        ToolSpec::new(
            "orchestrate_team",
            "Adaptively selects topology and schedules heterogeneous Native/ACP/CLI executors over shared blackboard.",
            s,
        )
        .with_read_only(false)
        .with_tags(vec!["orchestrator".to_owned(), "multi_agent".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let req: OrchestrationRequest = serde_json::from_value(args).map_err(|e| {
            CoreError::tool(
                "orchestrate_team",
                format!("invalid OrchestrationRequest arguments: {e}"),
            )
        })?;
        let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
        let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            ctx.session_id.clone(),
            Arc::clone(&log),
            self.config.default_budget,
            Vec::new(),
        ));
        let exec_ctx = ExecutionContext {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            workspace_root: ctx.workspace_root.clone(),
            work_dir: ctx.work_dir.clone(),
            session,
            event_log: log,
            blackboard: Arc::clone(&self.fallback_blackboard),
            sandbox: ctx.sandbox.clone(),
            sandbox_handle: ctx.sandbox_handle.clone(),
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: ctx.env.clone(),
            cancel_rx: ctx.cancel.clone(),
        };
        let plugin = MultiAgentOrchestratorPlugin::new(
            self.config.clone(),
            Arc::clone(&self.executor_registry),
            Some(Arc::clone(&self.fallback_blackboard)),
        );
        let res = plugin.orchestrate(req, &exec_ctx).await?;
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&res)?))
    }
}

struct ListAvailableExecutorsTool {
    executor_registry: Arc<ExecutorRegistry>,
}

#[derive(Serialize)]
struct ExecutorSummary<'a> {
    id: &'a str,
    kind: ExecutorKind,
    capabilities: &'a AgentCapabilities,
}

#[async_trait]
impl Tool for ListAvailableExecutorsTool {
    fn spec(&self) -> ToolSpec {
        let mut s = BTreeMap::new();
        s.insert("type".to_owned(), json!("object"));
        s.insert("properties".to_owned(), json!({}));
        ToolSpec::new(
            "list_available_executors",
            "Lists all registered Native, ACP, and GenericCli AgentExecutors and their capabilities.",
            s,
        )
        .with_read_only(true)
        .with_tags(vec!["orchestrator".to_owned(), "executors".to_owned()])
    }

    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let executors = self.executor_registry.list();
        let summaries: Vec<ExecutorSummary<'_>> = executors
            .iter()
            .map(|e| ExecutorSummary {
                id: e.id(),
                kind: e.kind(),
                capabilities: e.capabilities(),
            })
            .collect();
        Ok(ToolOutput::ok(serde_json::to_string_pretty(&summaries)?))
    }
}

// Keep unused RunTermination import clean via helper if needed; check if RunTermination is used
#[allow(dead_code)]
fn _is_completed(t: &RunTermination) -> bool {
    matches!(t, RunTermination::Completed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qioqio_core::{SessionId, SessionState};
    use std::sync::Mutex;

    struct MockExecutor {
        id: String,
        kind: ExecutorKind,
        caps: AgentCapabilities,
        output: String,
        recorded_prompts: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl AgentExecutor for MockExecutor {
        fn id(&self) -> &str {
            &self.id
        }

        fn kind(&self) -> ExecutorKind {
            self.kind.clone()
        }

        fn capabilities(&self) -> &AgentCapabilities {
            &self.caps
        }

        async fn execute(
            &self,
            task: AgentTask,
            ctx: &ExecutionContext,
        ) -> CoreResult<AgentRunOutcome> {
            self.recorded_prompts.lock().unwrap().push(task.prompt.clone());
            Ok(AgentRunOutcome {
                task_id: task.task_id,
                agent_id: ctx.agent_id.clone(),
                executor_kind: self.kind.clone(),
                final_output: self.output.clone(),
                steps: 1,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Default::default()
                },
                head_event_id: None,
                verified: true,
                termination: RunTermination::Completed,
            })
        }

        async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
            Ok(())
        }
    }

    fn make_exec_ctx(bb: Arc<dyn BlackboardStore>) -> ExecutionContext {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("orch"),
            workspace_root: std::path::PathBuf::from("."),
            work_dir: std::path::PathBuf::from("."),
            session,
            event_log: log,
            blackboard: bb,
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        }
    }

    #[tokio::test]
    async fn m11_adaptive_topology_mixed_pool_swarm_and_capped_debate() {
        let reg = Arc::new(ExecutorRegistry::new());
        let prompts = Arc::new(Mutex::new(Vec::new()));

        reg.register(Arc::new(MockExecutor {
            id: "native-planner".to_owned(),
            kind: ExecutorKind::Native,
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::Native,
                supports_mcp: true,
                supports_streaming: true,
                supports_blackboard: true,
                supports_cancel: true,
                declared_tools: vec![],
                supported_roles: vec!["planner".to_owned(), "reviewer".to_owned(), "dev".to_owned()],
            },
            output: "APPROVE: architecture sound".to_owned(),
            recorded_prompts: Arc::clone(&prompts),
        }))
        .unwrap();

        reg.register(Arc::new(MockExecutor {
            id: "acp-claude".to_owned(),
            kind: ExecutorKind::Acp {
                adapter: "claude-agent-acp".to_owned(),
            },
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::Acp {
                    adapter: "claude-agent-acp".to_owned(),
                },
                supports_mcp: true,
                supports_streaming: true,
                supports_blackboard: true,
                supports_cancel: true,
                declared_tools: vec![],
                supported_roles: vec!["worker".to_owned(), "reviewer".to_owned()],
            },
            output: "APPROVE via acp-claude (claude)".to_owned(),
            recorded_prompts: Arc::clone(&prompts),
        }))
        .unwrap();

        reg.register(Arc::new(MockExecutor {
            id: "cli-codex".to_owned(),
            kind: ExecutorKind::GenericCli {
                command: "codex".to_owned(),
            },
            caps: AgentCapabilities {
                executor_kind: ExecutorKind::GenericCli {
                    command: "codex".to_owned(),
                },
                supports_mcp: false,
                supports_streaming: false,
                supports_blackboard: false,
                supports_cancel: false,
                declared_tools: vec![],
                supported_roles: vec!["worker".to_owned(), "reviewer".to_owned()],
            },
            output: "REJECT: missing edge-case validation (codex)".to_owned(),
            recorded_prompts: Arc::clone(&prompts),
        }))
        .unwrap();

        let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
        let plugin = MultiAgentOrchestratorPlugin::new(
            MultiAgentOrchestratorConfig::default(),
            Arc::clone(&reg),
            Some(Arc::clone(&bb)),
        );
        let ctx = make_exec_ctx(Arc::clone(&bb));

        // 1. Default Single on simple task
        let single_req = OrchestrationRequest {
            goal: "Fix typo".to_owned(),
            topology: None,
            subtasks: Vec::new(),
            verifiability: 0.9,
            parallelizability: 0.1,
            write_coupling: 0.8,
            side_effect_risk: 0.1,
            needs_debate: false,
        };
        assert_eq!(
            plugin.select_topology(&single_req),
            OrchestrationTopology::Single
        );
        let single_res = plugin.orchestrate(single_req, &ctx).await.unwrap();
        assert_eq!(single_res.selected_topology, OrchestrationTopology::Single);

        // 2. OrchestratorWorker across mixed Native + Acp + GenericCli
        let ow_req = OrchestrationRequest {
            goal: "Implement feature".to_owned(),
            topology: Some(OrchestrationTopology::OrchestratorWorker),
            subtasks: vec![
                SubtaskSpec {
                    key: "part_acp".to_owned(),
                    prompt: "Write module A".to_owned(),
                    role: "worker".to_owned(),
                    preferred_kind: Some(ExecutorKindTag::Acp),
                    capability_filter: CapabilityFilterSnapshot::default(),
                    claim_lease_secs: 60,
                },
                SubtaskSpec {
                    key: "part_cli".to_owned(),
                    prompt: "Write module B".to_owned(),
                    role: "worker".to_owned(),
                    preferred_kind: Some(ExecutorKindTag::GenericCli),
                    capability_filter: CapabilityFilterSnapshot::default(),
                    claim_lease_secs: 60,
                },
            ],
            verifiability: 0.8,
            parallelizability: 0.8,
            write_coupling: 0.3,
            side_effect_risk: 0.2,
            needs_debate: false,
        };
        let ow_res = plugin.orchestrate(ow_req, &ctx).await.unwrap();
        assert_eq!(
            ow_res.selected_topology,
            OrchestrationTopology::OrchestratorWorker
        );
        assert_eq!(ow_res.worker_outcomes.len(), 2);
        assert!(bb.read("finding/part_acp").await.unwrap().is_some());
        assert!(bb.list_intents().await.unwrap().is_empty());

        // 3. BlackboardSwarm adaptive selection
        let swarm_req = OrchestrationRequest {
            goal: "Audit files in parallel".to_owned(),
            topology: None,
            subtasks: Vec::new(),
            verifiability: 0.8,
            parallelizability: 0.9,
            write_coupling: 0.2,
            side_effect_risk: 0.2,
            needs_debate: false,
        };
        let swarm_res = plugin.orchestrate(swarm_req, &ctx).await.unwrap();
        assert_eq!(
            swarm_res.selected_topology,
            OrchestrationTopology::BlackboardSwarm
        );
        assert!(bb.read("swarm/goal").await.unwrap().is_some());

        // 4. GroupDebate clamped to <= 2 rounds, anonymized before round 2, preserves minority dissent
        prompts.lock().unwrap().clear();
        let debate_req = OrchestrationRequest {
            goal: "Choose database migration strategy".to_owned(),
            topology: Some(OrchestrationTopology::GroupDebate { max_rounds: 9 }),
            subtasks: Vec::new(),
            verifiability: 0.2,
            parallelizability: 0.5,
            write_coupling: 0.5,
            side_effect_risk: 0.8,
            needs_debate: true,
        };
        let debate_res = plugin.orchestrate(debate_req, &ctx).await.unwrap();
        assert_eq!(
            debate_res.selected_topology,
            OrchestrationTopology::GroupDebate { max_rounds: 2 }
        );
        assert_eq!(debate_res.rounds_executed, 2);
        assert_eq!(debate_res.minority_dissents.len(), 1);
        assert!(debate_res.minority_dissents[0].contains("REJECT"));
        assert!(bb.read("debate/minority_dissent").await.unwrap().is_some());

        // Check Round 2 prompts do NOT contain raw executor/model names from Round 1
        {
            let captured = prompts.lock().unwrap();
            let r2_prompts: Vec<&String> = captured
                .iter()
                .filter(|p| p.contains("Debate Round 2"))
                .collect();
            assert_eq!(r2_prompts.len(), 3);
            for p in r2_prompts {
                assert!(!p.contains("acp-claude"));
                assert!(!p.contains("cli-codex"));
                assert!(!p.contains("claude"));
                assert!(!p.contains("codex"));
                assert!(p.contains("Participant 1"));
                assert!(p.contains("[REDACTED_IDENTITY]"));
            }
        }

        // Verify all BlackboardMutation events form a strictly linear parent_id chain (no forks)
        let events = ctx.event_log.all_events().await.unwrap();
        assert!(!events.is_empty());
        let mut seen_parents = std::collections::HashSet::new();
        for ev in &events {
            if let Some(pid) = &ev.parent_id {
                assert!(
                    seen_parents.insert(pid.clone()),
                    "forked parent_id detected in EventLog: {pid}"
                );
            }
        }
    }
}
