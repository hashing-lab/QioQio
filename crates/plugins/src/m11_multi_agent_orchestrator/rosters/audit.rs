use std::collections::BTreeSet;
use std::sync::Arc;

use qioqio_core::{
    AgentId, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, CoreError, CoreResult,
    ExecutionContext, ExecutorRegistry, TokenUsage,
};
use qioqio_tools::{
    SubagentDelegate, SubagentOutcome, SubagentRequest, SubagentStrategy,
};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use crate::m08_clean_critic::{
    CitationVerifier, FalsificationChallenge, FalsificationReport, FalsificationTarget,
    ReviewVerdict,
};

use super::super::delegate::{OrchestratorSubagentDelegate, fallback_tool_context_from_exec};
use super::super::runtime::{make_task, select_executor_for};
use super::super::types::{
    CapabilityFilterSnapshot, MultiAgentOrchestratorConfig, OrchestratorRuntimeOptions, PLUGIN_ID,
    RosterExecutionRequest, RosterExecutionResult, SubtaskSpec, TeamRosterPreset,
    WorkerOutcomeRecord,
};
use super::shared::{RoleSubagentSpec, outcome_from_subagent, run_role_subagent};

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

pub(super) async fn run_audit_wolfpack(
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
                            max_tokens: None,
                            token_budget_pct: None,
                            compaction_max_tokens: None,
                            target_files: files,
                            roster_role: Some(h_key.to_owned()),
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
                    subagent_id: None,
                    effective_model_tier: None,
                    frontier_slot_busy: false,
                    branch_group_id: None,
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
