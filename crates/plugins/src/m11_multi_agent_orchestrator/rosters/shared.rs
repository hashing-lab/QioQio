use std::collections::BTreeSet;
use std::sync::Arc;

use qioqio_core::{
    AgentId, AgentRunOutcome, CoreError, CoreResult, ExecutionContext, ExecutorKind,
    ExecutorRegistry, RunTermination, SandboxHandle, SandboxKind, SandboxProvider, SandboxSpec,
    TokenUsage,
};
use qioqio_tools::{SubagentDelegate, SubagentOutcome, SubagentRequest, SubagentStrategy};

use crate::m08_clean_critic::CitationVerifier;

use super::super::delegate::{OrchestratorSubagentDelegate, fallback_tool_context_from_exec};
use super::super::runtime::{make_task, select_executor_for};
use super::super::types::{
    CapabilityFilterSnapshot, MultiAgentOrchestratorConfig, PLUGIN_ID, SubtaskSpec,
    WorkerOutcomeRecord,
};

pub(crate) fn outcome_from_subagent(
    role_key: &str,
    executor_str: &str,
    sub: &SubagentOutcome,
) -> WorkerOutcomeRecord {
    WorkerOutcomeRecord {
        subtask_key: role_key.to_owned(),
        executor_id: executor_str.to_owned(),
        executor_kind: if let Some(adapter) = executor_str.strip_prefix("acp:") {
            ExecutorKind::Acp {
                adapter: adapter.to_owned(),
            }
        } else if let Some(cmd) = executor_str.strip_prefix("cli:") {
            ExecutorKind::GenericCli {
                command: cmd.to_owned(),
            }
        } else {
            ExecutorKind::Native
        },
        outcome: AgentRunOutcome {
            task_id: qioqio_core::TaskId::new(),
            agent_id: AgentId::from_string(role_key),
            executor_kind: ExecutorKind::Native,
            final_output: sub.summary.clone(),
            steps: usize::try_from(sub.used_steps).unwrap_or(0),
            usage: TokenUsage {
                input_tokens: sub.used_tokens,
                output_tokens: 0,
                ..Default::default()
            },
            head_event_id: None,
            verified: !sub.aborted,
            termination: if sub.aborted {
                RunTermination::Cancelled
            } else {
                RunTermination::Completed
            },
        },
    }
}

pub(super) struct RoleSubagentSpec<'a> {
    pub(super) role_key: &'a str,
    pub(super) strategy: SubagentStrategy,
    pub(super) prompt: String,
    pub(super) target_files: Vec<String>,
    pub(super) prefer_role: &'a str,
}

pub(super) async fn run_role_subagent(
    config: &MultiAgentOrchestratorConfig,
    executor_registry: &ExecutorRegistry,
    delegate: &OrchestratorSubagentDelegate,
    base_ctx: &ExecutionContext,
    role: RoleSubagentSpec<'_>,
) -> CoreResult<(SubagentOutcome, Option<WorkerOutcomeRecord>)> {
    if executor_registry.list().is_empty() {
        let mut tctx = fallback_tool_context_from_exec(base_ctx);
        tctx.agent_id = AgentId::from_string(role.role_key);
        tctx.read_only = role.strategy == SubagentStrategy::StaticSearch;
        let sub_req = SubagentRequest {
            task: role.prompt,
            executor: "native".to_owned(),
            strategy: role.strategy,
            max_steps: None,
            max_tokens: None,
            token_budget_pct: None,
            compaction_max_tokens: None,
            target_files: role.target_files,
            roster_role: Some(role.role_key.to_owned()),
            context_notes: None,
            work_dir: None,
            max_wall_secs: None,
            env: Default::default(),
            model_tier: None,
            resume_subagent_id: None,
            branch_group_id: None,
            cancel_siblings_on_success: false,
            isolation: Default::default(),
        };
        let sub = delegate.spawn(&tctx, sub_req).await?;
        let w = outcome_from_subagent(role.role_key, "native", &sub);
        return Ok((sub, Some(w)));
    }

    let spec = SubtaskSpec {
        key: role.role_key.to_owned(),
        prompt: role.prompt,
        role: role.prefer_role.to_owned(),
        preferred_kind: None,
        capability_filter: CapabilityFilterSnapshot::default(),
        claim_lease_secs: config.default_lease_secs,
    };
    let executor =
        select_executor_for(executor_registry, &spec, &BTreeSet::new()).ok_or_else(|| {
            CoreError::plugin(
                PLUGIN_ID,
                format!("no executor available for roster role '{}'", role.role_key),
            )
        })?;
    let mut ctx = base_ctx.clone();
    ctx.agent_id = AgentId::from_string(role.role_key);
    let (out, serialized) = delegate
        .gate()
        .run_gated(|| executor.execute(make_task(config, spec.prompt, spec.role), &ctx))
        .await?;
    let file_line_refs = CitationVerifier::extract_citations(&out.final_output)
        .into_iter()
        .map(|c| c.raw)
        .collect();
    let sub = SubagentOutcome {
        summary: out.final_output.clone(),
        evidence_event_ids: out
            .head_event_id
            .as_ref()
            .map(|e| vec![e.to_string()])
            .unwrap_or_default(),
        file_line_refs,
        used_steps: u32::try_from(out.steps).unwrap_or(0),
        used_tokens: out.usage.total_tokens(),
        serialized_due_to_429: serialized,
        aborted: matches!(out.termination, RunTermination::Cancelled),
        subagent_id: None,
        effective_model_tier: None,
        frontier_slot_busy: false,
        branch_group_id: None,
    };
    let w = WorkerOutcomeRecord {
        subtask_key: role.role_key.to_owned(),
        executor_id: executor.id().to_owned(),
        executor_kind: executor.kind(),
        outcome: out,
    };
    Ok((sub, Some(w)))
}

pub(super) async fn provision_builder_worktree(
    provider: Option<&Arc<dyn SandboxProvider>>,
    base_ctx: &ExecutionContext,
) -> CoreResult<Option<SandboxHandle>> {
    let Some(sb) = provider.or(base_ctx.sandbox.as_ref()) else {
        return Ok(None);
    };
    let mut spec = SandboxSpec::local(&base_ctx.workspace_root);
    spec.kind = if sb.kind() == SandboxKind::GitWorktree {
        SandboxKind::GitWorktree
    } else {
        sb.kind()
    };
    let handle = sb.provision(&spec).await?;
    Ok(Some(handle))
}
