use std::collections::BTreeSet;
use std::sync::Arc;

use qioqio_core::{
    AgentId, AgentRunOutcome, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, CoreError,
    CoreResult, ExecutionContext, ExecutorKind, ExecutorRegistry, RunTermination, SandboxHandle,
    SandboxKind, SandboxProvider, SandboxSpec, TokenUsage,
};
use qioqio_tools::{SubagentDelegate, SubagentOutcome, SubagentRequest, SubagentStrategy};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use crate::m08_clean_critic::{
    CitationVerifier, FalsificationChallenge, FalsificationReport, FalsificationTarget,
    ReviewVerdict,
};

use super::delegate::{OrchestratorSubagentDelegate, fallback_tool_context_from_exec};
use super::roster_ctf::run_ctf_strike;
use super::runtime::{make_task, select_executor_for};
use super::types::{
    CapabilityFilterSnapshot, MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, PLUGIN_ID,
    RosterExecutionRequest, RosterExecutionResult, SubtaskSpec, TeamRosterPreset,
    WorkerOutcomeRecord,
};

pub(crate) async fn run_roster_preset(
    config: &MultiAgentOrchestratorConfig,
    executor_registry: &Arc<ExecutorRegistry>,
    options: &OrchestratorRuntimeOptions,
    delegate: &OrchestratorSubagentDelegate,
    req: RosterExecutionRequest,
    base_ctx: &ExecutionContext,
) -> CoreResult<RosterExecutionResult> {
    match req.preset {
        TeamRosterPreset::DevSquad => {
            run_dev_squad(config, executor_registry, options, delegate, req, base_ctx).await
        }
        TeamRosterPreset::AuditWolfpack => {
            run_audit_wolfpack(config, executor_registry, options, delegate, req, base_ctx).await
        }
        TeamRosterPreset::CtfStrike => {
            run_ctf_strike(config, executor_registry, options, delegate, req, base_ctx).await
        }
    }
}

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

struct RoleSubagentSpec<'a> {
    role_key: &'a str,
    strategy: SubagentStrategy,
    prompt: String,
    target_files: Vec<String>,
    prefer_role: &'a str,
}

async fn run_role_subagent(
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
            token_budget_pct: None,
            target_files: role.target_files,
            roster_role: Some(role.role_key.to_owned()),
            context_notes: None,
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
    };
    let w = WorkerOutcomeRecord {
        subtask_key: role.role_key.to_owned(),
        executor_id: executor.id().to_owned(),
        executor_kind: executor.kind(),
        outcome: out,
    };
    Ok((sub, Some(w)))
}

async fn provision_builder_worktree(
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

async fn run_dev_squad(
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
                            token_budget_pct: None,
                            target_files: files,
                            roster_role: Some(spec.key.clone()),
                            context_notes: None,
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

fn parse_falsification_targets(
    hunter_key: &str,
    output: &str,
    default_files: &[String],
) -> Vec<FalsificationTarget> {
    if let Ok(val) = serde_json::from_str::<Value>(output.trim()) {
        let arr_opt = val
            .get("findings")
            .and_then(Value::as_array)
            .or_else(|| val.as_array());
        if let Some(arr) = arr_opt {
            let mut out = Vec::new();
            for (idx, item) in arr.iter().enumerate() {
                let id = item
                    .get("finding_id")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{hunter_key}-{}", idx + 1));
                let title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(hunter_key)
                    .to_owned();
                let claim = item
                    .get("claim")
                    .or_else(|| item.get("description"))
                    .and_then(Value::as_str)
                    .unwrap_or(output)
                    .to_owned();
                let evidence_refs = item
                    .get("evidence_refs")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let target_files = item
                    .get("target_files")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_else(|| default_files.to_vec());
                out.push(FalsificationTarget {
                    finding_id: id,
                    title,
                    claim,
                    evidence_refs,
                    target_files,
                });
            }
            if !out.is_empty() {
                return out;
            }
        }
    }

    let trimmed = output.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let refs = CitationVerifier::extract_citations(trimmed)
        .into_iter()
        .map(|c| c.raw)
        .collect();
    vec![FalsificationTarget {
        finding_id: format!("{hunter_key}-1"),
        title: format!("{hunter_key} finding"),
        claim: trimmed.to_owned(),
        evidence_refs: refs,
        target_files: default_files.to_vec(),
    }]
}

async fn run_audit_wolfpack(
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

    let lead_prompt = format!(
        "AuditWolfpack Lead phase for '{}'. Scope target files: {}",
        req.goal,
        req.target_files.join(", ")
    );
    let (lead_sub, lead_w) = run_role_subagent(
        config,
        executor_registry,
        delegate,
        base_ctx,
        RoleSubagentSpec {
            role_key: "lead",
            strategy: SubagentStrategy::StaticSearch,
            prompt: lead_prompt,
            target_files: req.target_files.clone(),
            prefer_role: "planner",
        },
    )
    .await?;
    serialized_429 |= lead_sub.serialized_due_to_429;
    if let Some(w) = lead_w {
        total_usage.accumulate(&w.outcome.usage);
        worker_outcomes.push(w);
    }
    subagent_outcomes.push(lead_sub.clone());

    let hunters = [
        (
            "hunter_state_auth",
            format!(
                "State & Access-Control Hunter (read-only StaticSearch) for '{}':\nLead notes: {}",
                req.goal, lead_sub.summary
            ),
        ),
        (
            "hunter_arithmetic_econ",
            format!(
                "Arithmetic & Economic Invariants Hunter (read-only StaticSearch) for '{}':\nLead notes: {}",
                req.goal, lead_sub.summary
            ),
        ),
    ];

    let mut join_set = JoinSet::new();
    for (h_key, h_prompt) in hunters {
        let cfg = config.clone();
        let reg = Arc::clone(executor_registry);
        let del = delegate.clone();
        let ctx = base_ctx.clone();
        let files = req.target_files.clone();
        let has_native_rt = options.native_runtime.is_some();

        join_set.spawn(async move {
            if has_native_rt {
                let mut tctx = fallback_tool_context_from_exec(&ctx);
                tctx.agent_id = AgentId::from_string(h_key);
                tctx.read_only = true;
                let sub = del
                    .spawn(
                        &tctx,
                        SubagentRequest {
                            task: h_prompt,
                            executor: "native".to_owned(),
                            strategy: SubagentStrategy::StaticSearch,
                            max_steps: None,
                            token_budget_pct: None,
                            target_files: files,
                            roster_role: Some(h_key.to_owned()),
                            context_notes: None,
                        },
                    )
                    .await?;
                let w = outcome_from_subagent(h_key, "native", &sub);
                Ok::<_, CoreError>((h_key, sub, w))
            } else {
                let spec = SubtaskSpec {
                    key: h_key.to_owned(),
                    prompt: h_prompt,
                    role: "hunter".to_owned(),
                    preferred_kind: None,
                    capability_filter: CapabilityFilterSnapshot::default(),
                    claim_lease_secs: cfg.default_lease_secs,
                };
                let exec = select_executor_for(&reg, &spec, &BTreeSet::new()).ok_or_else(|| {
                    CoreError::plugin(PLUGIN_ID, format!("no executor for hunter '{h_key}'"))
                })?;
                let mut h_ctx = ctx.clone();
                h_ctx.agent_id = AgentId::from_string(h_key);
                let (out, ser) = del
                    .gate()
                    .run_gated(|| exec.execute(make_task(&cfg, spec.prompt, spec.role), &h_ctx))
                    .await?;
                let sub = SubagentOutcome {
                    summary: out.final_output.clone(),
                    evidence_event_ids: out
                        .head_event_id
                        .as_ref()
                        .map(|e| vec![e.to_string()])
                        .unwrap_or_default(),
                    file_line_refs: CitationVerifier::extract_citations(&out.final_output)
                        .into_iter()
                        .map(|c| c.raw)
                        .collect(),
                    used_steps: u32::try_from(out.steps).unwrap_or(0),
                    used_tokens: out.usage.total_tokens(),
                    serialized_due_to_429: ser,
                    aborted: false,
                };
                let w = WorkerOutcomeRecord {
                    subtask_key: h_key.to_owned(),
                    executor_id: exec.id().to_owned(),
                    executor_kind: exec.kind(),
                    outcome: out,
                };
                Ok((h_key, sub, w))
            }
        });
    }

    let mut targets = Vec::new();
    while let Some(res) = join_set.join_next().await {
        let (h_key, sub, w) =
            res.map_err(|e| CoreError::plugin(PLUGIN_ID, format!("hunter panicked: {e}")))??;
        serialized_429 |= sub.serialized_due_to_429;
        total_usage.accumulate(&w.outcome.usage);
        targets.extend(parse_falsification_targets(
            h_key,
            &sub.summary,
            &req.target_files,
        ));
        subagent_outcomes.push(sub);
        worker_outcomes.push(w);
    }

    let falsification_report = if let Some(da) = &options.devils_advocate {
        if targets.is_empty() {
            FalsificationReport {
                challenges: Vec::new(),
                survived_count: 0,
                falsified_count: 0,
            }
        } else {
            da.challenge_findings(&targets, &base_ctx.work_dir).await?
        }
    } else if !targets.is_empty() {
        let da_prompt = format!(
            "Devil's Advocate falsification: evaluate these findings:\n{}",
            serde_json::to_string_pretty(&targets)?
        );
        let (da_sub, da_w) = run_role_subagent(
            config,
            executor_registry,
            delegate,
            base_ctx,
            RoleSubagentSpec {
                role_key: "devils_advocate",
                strategy: SubagentStrategy::StaticSearch,
                prompt: da_prompt,
                target_files: req.target_files.clone(),
                prefer_role: "reviewer",
            },
        )
        .await?;
        serialized_429 |= da_sub.serialized_due_to_429;
        if let Some(w) = da_w {
            total_usage.accumulate(&w.outcome.usage);
            worker_outcomes.push(w);
        }
        subagent_outcomes.push(da_sub.clone());

        let falsify_all = da_sub.summary.to_ascii_lowercase().contains("falsified");
        let challenges: Vec<FalsificationChallenge> = targets
            .iter()
            .map(|t| FalsificationChallenge {
                finding_id: t.finding_id.clone(),
                falsified: falsify_all,
                confidence: 0.7,
                counter_evidence: da_sub.summary.clone(),
                missing_preconditions: Vec::new(),
                verdict: if falsify_all {
                    ReviewVerdict::RequestChanges
                } else {
                    ReviewVerdict::Approve
                },
            })
            .collect();
        let falsified_count = challenges.iter().filter(|c| c.falsified).count();
        let survived_count = challenges.len().saturating_sub(falsified_count);
        FalsificationReport {
            challenges,
            survived_count,
            falsified_count,
        }
    } else {
        FalsificationReport {
            challenges: Vec::new(),
            survived_count: 0,
            falsified_count: 0,
        }
    };

    let falsified_ids: BTreeSet<&str> = falsification_report
        .challenges
        .iter()
        .filter(|c| c.falsified)
        .map(|c| c.finding_id.as_str())
        .collect();
    let surviving_findings: Vec<String> = targets
        .iter()
        .filter(|t| !falsified_ids.contains(t.finding_id.as_str()))
        .map(|t| format!("[{}] {}: {}", t.finding_id, t.title, t.claim))
        .collect();

    let _ = base_ctx
        .blackboard
        .write(BlackboardEntry::new(
            "audit/surviving_findings",
            BlackboardLayer::Core,
            BlackboardEntryKind::Finding,
            json!(surviving_findings),
            base_ctx.agent_id.clone(),
        ))
        .await;

    let final_summary = format!(
        "AuditWolfpack complete: {} surviving finding(s), {} falsified by Devil's Advocate.",
        falsification_report.survived_count, falsification_report.falsified_count
    );

    Ok(RosterExecutionResult {
        preset: TeamRosterPreset::AuditWolfpack,
        worker_outcomes,
        subagent_outcomes,
        final_summary,
        falsification_report: Some(falsification_report),
        surviving_findings,
        verified_deliverable: None,
        short_circuited: false,
        serialized_due_to_429: serialized_429,
        total_usage,
    })
}
