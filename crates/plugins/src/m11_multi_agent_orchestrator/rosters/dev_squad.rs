use std::collections::BTreeSet;
use std::sync::Arc;

use qioqio_core::{
    AgentId, CoreError, CoreResult, ExecutionContext, ExecutorRegistry, TokenUsage,
};
use qioqio_tools::{
    SubagentDelegate, SubagentOutcome, SubagentRequest, SubagentStrategy,
};
use tokio::task::JoinSet;

use super::super::delegate::{OrchestratorSubagentDelegate, fallback_tool_context_from_exec};
use super::super::runtime::{make_task, select_executor_for};
use super::super::types::{
    CapabilityFilterSnapshot, MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, PLUGIN_ID,
    RosterExecutionRequest, RosterExecutionResult, SubtaskSpec, TeamRosterPreset,
    WorkerOutcomeRecord,
};
use super::shared::{
    RoleSubagentSpec, outcome_from_subagent, provision_builder_worktree, run_role_subagent,
};

pub(super) async fn run_dev_squad(
    config: &MultiAgentOrchestratorConfig,
    executor_registry: &Arc<ExecutorRegistry>,
    options: &OrchestratorRuntimeOptions,
    delegate: &OrchestratorSubagentDelegate,
    req: RosterExecutionRequest,
    base_ctx: &ExecutionContext,
) -> CoreResult<RosterExecutionResult> {
    let mut worker_outcomes = Vec::new();
    let mut subagent_outcomes = Vec::new();
    let mut total_usage = TokenUsage::default();
    let mut serialized_429 = false;

    let arch_prompt = format!(
        "Architect phase for goal: {}\nTarget files: {}\nProduce a concise plan or JSON subtasks.",
        req.goal,
        req.target_files.join(", ")
    );
    let (arch_sub, arch_w) = run_role_subagent(
        config,
        executor_registry,
        delegate,
        base_ctx,
        RoleSubagentSpec {
            role_key: "architect",
            strategy: SubagentStrategy::StaticSearch,
            prompt: arch_prompt,
            target_files: req.target_files.clone(),
            prefer_role: "planner",
        },
    )
    .await?;
    serialized_429 |= arch_sub.serialized_due_to_429;
    if let Some(w) = arch_w {
        total_usage.accumulate(&w.outcome.usage);
        worker_outcomes.push(w);
    }
    subagent_outcomes.push(arch_sub.clone());

    let mut builder_tasks = req.subtasks.clone();
    if builder_tasks.is_empty()
        && let Ok(parsed) = serde_json::from_str::<Vec<SubtaskSpec>>(&arch_sub.summary)
    {
        builder_tasks = parsed;
    }
    if builder_tasks.is_empty() {
        if req.target_files.len() > 1 {
            for (idx, f) in req.target_files.iter().enumerate() {
                builder_tasks.push(SubtaskSpec {
                    key: format!("builder_{}", idx + 1),
                    prompt: format!("Implement changes for {} in {}", req.goal, f),
                    role: "worker".to_owned(),
                    preferred_kind: None,
                    capability_filter: CapabilityFilterSnapshot::default(),
                    claim_lease_secs: config.default_lease_secs,
                });
            }
        } else {
            builder_tasks.push(SubtaskSpec {
                key: "builder_1".to_owned(),
                prompt: format!(
                    "Implement goal '{}' following architect plan:\n{}",
                    req.goal, arch_sub.summary
                ),
                role: "worker".to_owned(),
                preferred_kind: None,
                capability_filter: CapabilityFilterSnapshot::default(),
                claim_lease_secs: config.default_lease_secs,
            });
        }
    }

    let mut join_set = JoinSet::new();
    for spec in builder_tasks {
        let mut w_ctx = base_ctx.clone();
        w_ctx.agent_id = AgentId::from_string(format!("builder-{}", spec.key));
        let sb_provider = options
            .sandbox_provider
            .clone()
            .or_else(|| base_ctx.sandbox.clone());
        let reg = Arc::clone(executor_registry);
        let cfg = config.clone();
        let del = delegate.clone();
        let files = req.target_files.clone();
        let has_native_rt = options.native_runtime.is_some();

        join_set.spawn(async move {
            let handle = provision_builder_worktree(sb_provider.as_ref(), &w_ctx).await?;
            if let Some(ref h) = handle {
                w_ctx.work_dir = h.work_dir.clone();
                w_ctx.sandbox_handle = Some(h.clone());
            }

            let res = if has_native_rt {
                let mut tctx = fallback_tool_context_from_exec(&w_ctx);
                tctx.read_only = false;
                let sub = del
                    .spawn(
                        &tctx,
                        SubagentRequest {
                            task: spec.prompt.clone(),
                            executor: "native".to_owned(),
                            strategy: SubagentStrategy::CompileExec,
                            max_steps: None,
                            max_tokens: None,
                            token_budget_pct: None,
                            compaction_max_tokens: None,
                            target_files: files,
                            roster_role: Some(spec.key.clone()),
                            context_notes: None,
                            work_dir: None,
                            max_wall_secs: None,
                            env: Default::default(),
                            model_tier: None,
                            resume_subagent_id: None,
                            branch_group_id: None,
                            cancel_siblings_on_success: false,
                            isolation: Default::default(),
                        },
                    )
                    .await?;
                let w = outcome_from_subagent(&spec.key, "native", &sub);
                Ok::<_, CoreError>((sub, w))
            } else {
                let exec = select_executor_for(&reg, &spec, &BTreeSet::new()).ok_or_else(|| {
                    CoreError::plugin(PLUGIN_ID, format!("no builder executor for '{}'", spec.key))
                })?;
                let (out, ser) = del
                    .gate()
                    .run_gated(|| exec.execute(make_task(&cfg, spec.prompt, spec.role), &w_ctx))
                    .await?;
                let sub = SubagentOutcome {
                    summary: out.final_output.clone(),
                    evidence_event_ids: out
                        .head_event_id
                        .as_ref()
                        .map(|e| vec![e.to_string()])
                        .unwrap_or_default(),
                    file_line_refs: Vec::new(),
                    used_steps: u32::try_from(out.steps).unwrap_or(0),
                    used_tokens: out.usage.total_tokens(),
                    serialized_due_to_429: ser,
                    aborted: false,
                    subagent_id: None,
                    effective_model_tier: None,
                    frontier_slot_busy: false,
                    branch_group_id: None,
                };
                let w = WorkerOutcomeRecord {
                    subtask_key: spec.key,
                    executor_id: exec.id().to_owned(),
                    executor_kind: exec.kind(),
                    outcome: out,
                };
                Ok((sub, w))
            };

            if let (Some(sb), Some(h)) = (sb_provider.as_ref(), handle.as_ref()) {
                let _ = sb.teardown(h).await;
            }
            res
        });
    }

    let mut builder_summaries = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        let (sub, w) =
            joined.map_err(|e| CoreError::plugin(PLUGIN_ID, format!("builder panicked: {e}")))??;
        serialized_429 |= sub.serialized_due_to_429;
        total_usage.accumulate(&w.outcome.usage);
        builder_summaries.push(format!("[{}]: {}", w.subtask_key, sub.summary));
        subagent_outcomes.push(sub);
        worker_outcomes.push(w);
    }

    let review_prompt = format!(
        "CleanReviewer phase for goal '{}'. Review builder outputs:\n{}",
        req.goal,
        builder_summaries.join("\n")
    );
    let (rev_sub, rev_w) = run_role_subagent(
        config,
        executor_registry,
        delegate,
        base_ctx,
        RoleSubagentSpec {
            role_key: "clean_reviewer",
            strategy: SubagentStrategy::StaticSearch,
            prompt: review_prompt,
            target_files: req.target_files,
            prefer_role: "reviewer",
        },
    )
    .await?;
    serialized_429 |= rev_sub.serialized_due_to_429;
    let final_summary = rev_sub.summary.clone();
    if let Some(w) = rev_w {
        total_usage.accumulate(&w.outcome.usage);
        worker_outcomes.push(w);
    }
    subagent_outcomes.push(rev_sub);

    Ok(RosterExecutionResult {
        preset: TeamRosterPreset::DevSquad,
        worker_outcomes,
        subagent_outcomes,
        final_summary,
        falsification_report: None,
        surviving_findings: Vec::new(),
        verified_deliverable: None,
        short_circuited: false,
        serialized_due_to_429: serialized_429,
        total_usage,
    })
}
