use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use qioqio_core::{
    AgentExecutor, AgentId, AgentTask, BlackboardEntry, BlackboardEntryKind, BlackboardLayer,
    BlackboardOp, CoreError, CoreResult, EventEnvelope, EventPayload, ExecutionContext,
    ExecutorKind, ExecutorKindTag, ExecutorRegistry, IntentClaim, TaskId, TokenUsage,
};
use qioqio_llm::is_rate_limit_error;
use serde_json::json;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinSet;

use super::delegate::ConcurrencyGate;
use super::types::{
    CapabilityFilterSnapshot, MultiAgentOrchestratorConfig, OrchestrationRequest,
    OrchestrationResult, OrchestrationTopology, PLUGIN_ID, SubtaskSpec, WorkerOutcomeRecord,
    anonymize_debate_positions, anonymize_text,
};

pub(crate) fn select_topology_for(
    executor_registry: &ExecutorRegistry,
    req: &OrchestrationRequest,
) -> OrchestrationTopology {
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

    let eligible = executor_registry.list();
    if eligible.len() <= 1 {
        return OrchestrationTopology::Single;
    }

    if req.needs_debate
        || (req.verifiability < 0.4 && req.side_effect_risk >= 0.6 && eligible.len() >= 2)
    {
        return OrchestrationTopology::GroupDebate { max_rounds: 2 };
    }

    let bb_capable = executor_registry
        .list_by_capability(&qioqio_core::CapabilityFilter {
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

pub(crate) fn select_executor_for(
    executor_registry: &ExecutorRegistry,
    spec: &SubtaskSpec,
    exclude_ids: &BTreeSet<String>,
) -> Option<Arc<dyn AgentExecutor>> {
    let mut filter = qioqio_core::CapabilityFilter::from(&spec.capability_filter);
    if filter.required_role.is_none() && !spec.role.is_empty() {
        filter.required_role = Some(spec.role.clone());
    }

    let mut candidates = executor_registry.list_by_capability(&filter);
    if candidates.is_empty() && filter.required_role.is_some() {
        filter.required_role = None;
        candidates = executor_registry.list_by_capability(&filter);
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
        let by_kind = executor_registry.list_by_kind(kind_tag);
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
        .or_else(|| executor_registry.list().into_iter().next())
}

pub(crate) async fn emit_bb_event(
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

pub(crate) fn make_task(
    config: &MultiAgentOrchestratorConfig,
    prompt: String,
    role: String,
) -> AgentTask {
    AgentTask {
        task_id: TaskId::new(),
        prompt,
        role,
        static_system_prefix: config.default_static_prefix.clone(),
        model: config.default_model.clone(),
        budget: config.default_budget,
        metadata: BTreeMap::new(),
    }
}

pub(crate) struct RuntimeExecutor<'a> {
    pub(crate) config: &'a MultiAgentOrchestratorConfig,
    pub(crate) executor_registry: &'a ExecutorRegistry,
    pub(crate) event_emit_lock: &'a Arc<AsyncMutex<()>>,
    pub(crate) gate: &'a ConcurrencyGate,
}

impl<'a> RuntimeExecutor<'a> {
    pub(crate) async fn orchestrate(
        &self,
        req: OrchestrationRequest,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<OrchestrationResult> {
        let topology = select_topology_for(self.executor_registry, &req);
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

        let executor = select_executor_for(self.executor_registry, &spec, &BTreeSet::new())
            .ok_or_else(|| CoreError::plugin(PLUGIN_ID, "no registered AgentExecutor available"))?;
        let res = executor
            .execute(make_task(self.config, spec.prompt, spec.role), base_ctx)
            .await;
        if let Err(ref err) = res
            && is_rate_limit_error(err)
        {
            self.gate.tracker().observe_429();
        }
        let outcome = res?;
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
            if let Some(planner) =
                select_executor_for(self.executor_registry, &planner_spec, &BTreeSet::new())
            {
                let plan_out = planner
                    .execute(
                        make_task(self.config, planner_spec.prompt, "planner".to_owned()),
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
        let final_summary = if let Some(reviewer) =
            select_executor_for(self.executor_registry, &synth_spec, &BTreeSet::new())
        {
            if let Ok(synth_out) = reviewer
                .execute(
                    make_task(self.config, synth_spec.prompt, "reviewer".to_owned()),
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
        emit_bb_event(
            self.event_emit_lock,
            base_ctx,
            BlackboardOp::Write,
            "swarm/goal".to_owned(),
            BlackboardLayer::Core,
            base_ctx.agent_id.clone(),
        )
        .await;

        let subtasks = if req.subtasks.is_empty() {
            self.executor_registry
                .list()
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
            emit_bb_event(
                self.event_emit_lock,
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

    pub(crate) async fn execute_parallel_subtasks(
        &self,
        subtasks: Vec<SubtaskSpec>,
        base_ctx: &ExecutionContext,
    ) -> CoreResult<Vec<WorkerOutcomeRecord>> {
        let mut used_ids = BTreeSet::new();
        let mut assignments = Vec::with_capacity(subtasks.len());
        for spec in subtasks {
            let executor = select_executor_for(self.executor_registry, &spec, &used_ids)
                .ok_or_else(|| {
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
            let task = make_task(self.config, spec.prompt.clone(), spec.role.clone());
            let event_lock = Arc::clone(self.event_emit_lock);
            let gate = self.gate.clone();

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
                emit_bb_event(
                    &event_lock,
                    &worker_ctx,
                    BlackboardOp::ClaimIntent,
                    lock_key.clone(),
                    BlackboardLayer::Working,
                    worker_agent.clone(),
                )
                .await;

                let exec_res = gate
                    .run_gated(|| executor.execute(task, &worker_ctx))
                    .await
                    .map(|(out, _serialized)| out);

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
                    emit_bb_event(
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
                emit_bb_event(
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
            let record =
                res.map_err(|e| CoreError::plugin(PLUGIN_ID, format!("worker panicked: {e}")))??;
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

        let mut round1_outcomes = Vec::with_capacity(executors.len());
        let mut total_usage = TokenUsage::default();
        let mut join_set = JoinSet::new();

        for (idx, exec) in executors.iter().enumerate() {
            let exec = Arc::clone(exec);
            let mut ctx = base_ctx.clone();
            ctx.agent_id = AgentId::from_string(format!("debater-{}", idx + 1));
            let task = make_task(
                self.config,
                format!(
                    "Debate Round 1 (independent assessment). State your clear position, key risks, and verdict (APPROVE or REJECT) for:\n{}",
                    req.goal
                ),
                "reviewer".to_owned(),
            );
            let gate = self.gate.clone();
            join_set.spawn(async move {
                let (out, _) = gate.run_gated(|| exec.execute(task, &ctx)).await?;
                Ok::<_, CoreError>((idx, exec.id().to_owned(), exec.kind(), out))
            });
        }

        while let Some(res) = join_set.join_next().await {
            let item =
                res.map_err(|e| CoreError::plugin(PLUGIN_ID, format!("debater panicked: {e}")))??;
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
                let task = make_task(
                    self.config,
                    format!(
                        "Debate Round 2 (Final). Review these anonymized peer positions for '{}', refine or defend your stance, and end with APPROVE or REJECT:\n\n{}",
                        req.goal, digest
                    ),
                    "reviewer".to_owned(),
                );
                let gate = self.gate.clone();
                r2_set.spawn(async move {
                    let (out, _) = gate.run_gated(|| exec.execute(task, &ctx)).await?;
                    Ok::<_, CoreError>((idx, exec.id().to_owned(), exec.kind(), out))
                });
            }

            let mut r2_items = Vec::new();
            while let Some(res) = r2_set.join_next().await {
                let item = res
                    .map_err(|e| CoreError::plugin(PLUGIN_ID, format!("debater panicked: {e}")))??;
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
            emit_bb_event(
                self.event_emit_lock,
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
