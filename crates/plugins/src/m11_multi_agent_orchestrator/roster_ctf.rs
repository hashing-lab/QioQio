use std::collections::BTreeSet;
use std::sync::Arc;

use qioqio_core::{
    AgentId, AgentRunOutcome, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, CoreError,
    CoreResult, ExecutionContext, ExecutorKind, ExecutorRegistry, RunTermination, TokenUsage,
};
use qioqio_tools::{SubagentDelegate, SubagentOutcome, SubagentRequest, SubagentStrategy};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::m04_state_blackboard::{
    BlackboardPluginConfig, DELIVERABLE_KEY_PREFIX, DeliverableRecord, DeliverableStatus,
    DeliverableWriteRequest, StateBlackboardPlugin,
};

use super::delegate::{OrchestratorSubagentDelegate, fallback_tool_context_from_exec};
use super::rosters::outcome_from_subagent;
use super::runtime::{make_task, select_executor_for};
use super::types::{
    CapabilityFilterSnapshot, CtfCandidateDeliverable, MultiAgentOrchestratorConfig,
    OrchestratorRuntimeOptions, PLUGIN_ID, RosterExecutionRequest, RosterExecutionResult,
    SubtaskSpec, TeamRosterPreset, WorkerOutcomeRecord,
};

pub(crate) fn extract_candidate_from_output(
    role: &str,
    output: &str,
) -> Option<CtfCandidateDeliverable> {
    if let Ok(val) = serde_json::from_str::<Value>(output.trim()) {
        if let Some(flag) = val.get("flag").and_then(Value::as_str) {
            return Some(CtfCandidateDeliverable {
                name: format!("ctf-flag-{role}"),
                kind: "flag".to_owned(),
                value: flag.to_owned(),
                evidence_event_id: val
                    .get("evidence_event_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                from_facts: Vec::new(),
            });
        }
        if let Some(deliv) = val.get("deliverable")
            && let Some(v) = deliv.get("value").and_then(Value::as_str)
        {
            return Some(CtfCandidateDeliverable {
                name: deliv
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("deliverable")
                    .to_owned(),
                kind: deliv
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("flag")
                    .to_owned(),
                value: v.to_owned(),
                evidence_event_id: deliv
                    .get("evidence_event_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                from_facts: Vec::new(),
            });
        }
    }

    for marker in ["FLAG{", "CTF{", "flag{"] {
        if let Some(start) = output.find(marker)
            && let Some(end_rel) = output[start..].find('}')
        {
            let flag = output[start..=start + end_rel].to_owned();
            return Some(CtfCandidateDeliverable {
                name: format!("ctf-flag-{role}"),
                kind: "flag".to_owned(),
                value: flag,
                evidence_event_id: None,
                from_facts: Vec::new(),
            });
        }
    }
    None
}

pub(crate) async fn run_ctf_strike(
    config: &MultiAgentOrchestratorConfig,
    executor_registry: &Arc<ExecutorRegistry>,
    options: &OrchestratorRuntimeOptions,
    delegate: &OrchestratorSubagentDelegate,
    req: RosterExecutionRequest,
    base_ctx: &ExecutionContext,
) -> CoreResult<RosterExecutionResult> {
    let cancel_token = CancellationToken::new();
    let (cancel_watch_tx, cancel_watch_rx) = watch::channel(false);

    if let Some(mut parent_rx) = base_ctx.cancel_rx.clone() {
        let tok = cancel_token.clone();
        let tx = cancel_watch_tx.clone();
        tokio::spawn(async move {
            if *parent_rx.borrow() || parent_rx.changed().await.is_ok() {
                tok.cancel();
                let _ = tx.send(true);
            }
        });
    }

    let m04 = options.blackboard_plugin.clone().unwrap_or_else(|| {
        Arc::new(StateBlackboardPlugin::new(
            BlackboardPluginConfig::default(),
            Arc::clone(&base_ctx.blackboard),
        ))
    });
    m04.register_verified_deliverable_cancel_token(cancel_token.clone());
    m04.register_verified_deliverable_watch(cancel_watch_tx.clone());

    let ctf_cmd = req
        .ctf_verifier_command
        .clone()
        .or_else(|| options.ctf_verifier_command.clone());

    let roles = [
        (
            "recon",
            SubagentStrategy::StaticSearch,
            "recon",
            format!("CTF Recon (StaticSearch) for '{}'", req.goal),
        ),
        (
            "exploiter",
            SubagentStrategy::CompileExec,
            "worker",
            format!("CTF Exploiter (CompileExec) for '{}'", req.goal),
        ),
    ];

    let verify_lock = Arc::new(AsyncMutex::new(()));
    let mut join_set = JoinSet::new();

    for (role_key, strategy, pref_role, prompt) in roles {
        let cfg = config.clone();
        let reg = Arc::clone(executor_registry);
        let del = delegate.clone();
        let mut w_ctx = base_ctx.clone();
        w_ctx.agent_id = AgentId::from_string(role_key);
        w_ctx.cancel_rx = Some(cancel_watch_rx.clone());
        let tok = cancel_token.clone();
        let has_native_rt = options.native_runtime.is_some();
        let files = req.target_files.clone();

        join_set.spawn(async move {
            tokio::select! {
                biased;
                _ = tok.cancelled() => {
                    Ok::<_, CoreError>((
                        role_key,
                        SubagentOutcome {
                            summary: "Short-circuited by verified deliverable.".to_owned(),
                            evidence_event_ids: Vec::new(),
                            file_line_refs: Vec::new(),
                            used_steps: 0,
                            used_tokens: 0,
                            serialized_due_to_429: false,
                            aborted: true,
                            subagent_id: None,
                            effective_model_tier: None,
                            frontier_slot_busy: false,
                            branch_group_id: None,
                        },
                        WorkerOutcomeRecord {
                            subtask_key: role_key.to_owned(),
                            executor_id: "cancelled".to_owned(),
                            executor_kind: ExecutorKind::Native,
                            outcome: AgentRunOutcome {
                                task_id: qioqio_core::TaskId::new(),
                                agent_id: AgentId::from_string(role_key),
                                executor_kind: ExecutorKind::Native,
                                final_output: "Short-circuited.".to_owned(),
                                steps: 0,
                                usage: TokenUsage::default(),
                                head_event_id: None,
                                verified: false,
                                termination: RunTermination::Cancelled,
                            },
                        },
                    ))
                }
                res = async {
                    if has_native_rt {
                        let mut tctx = fallback_tool_context_from_exec(&w_ctx);
                        tctx.read_only = strategy == SubagentStrategy::StaticSearch;
                        let sub = del
                            .spawn(
                                &tctx,
                                SubagentRequest {
                                    task: prompt,
                                    executor: "native".to_owned(),
                                    strategy,
                                    max_steps: None,
                                    max_tokens: None,
                                    token_budget_pct: None,
                                    compaction_max_tokens: None,
                                    target_files: files,
                                    roster_role: Some(role_key.to_owned()),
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
                        let w = outcome_from_subagent(role_key, "native", &sub);
                        Ok((role_key, sub, w))
                    } else {
                        let spec = SubtaskSpec {
                            key: role_key.to_owned(),
                            prompt,
                            role: pref_role.to_owned(),
                            preferred_kind: None,
                            capability_filter: CapabilityFilterSnapshot::default(),
                            claim_lease_secs: cfg.default_lease_secs,
                        };
                        let exec = select_executor_for(&reg, &spec, &BTreeSet::new()).ok_or_else(|| {
                            CoreError::plugin(PLUGIN_ID, format!("no executor for '{role_key}'"))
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
                            aborted: matches!(out.termination, RunTermination::Cancelled),
                            subagent_id: None,
                            effective_model_tier: None,
                            frontier_slot_busy: false,
                            branch_group_id: None,
                        };
                        let w = WorkerOutcomeRecord {
                            subtask_key: role_key.to_owned(),
                            executor_id: exec.id().to_owned(),
                            executor_kind: exec.kind(),
                            outcome: out,
                        };
                        Ok((role_key, sub, w))
                    }
                } => res,
            }
        });
    }

    let mut worker_outcomes = Vec::new();
    let mut subagent_outcomes = Vec::new();
    let mut total_usage = TokenUsage::default();
    let mut serialized_429 = false;
    let mut verified_deliverable: Option<DeliverableRecord> = None;
    let mut short_circuited = false;

    while let Some(joined) = join_set.join_next().await {
        let (role_key, sub, w) = match joined {
            Ok(Ok(tuple)) => tuple,
            Ok(Err(err)) => return Err(err),
            Err(join_err) if join_err.is_cancelled() => continue,
            Err(join_err) => {
                return Err(CoreError::plugin(
                    PLUGIN_ID,
                    format!("ctf-strike task panicked: {join_err}"),
                ));
            }
        };

        serialized_429 |= sub.serialized_due_to_429;
        total_usage.accumulate(&w.outcome.usage);

        let mut candidate = extract_candidate_from_output(role_key, &sub.summary);
        if candidate.is_none()
            && let Ok(Some(bb_entry)) = base_ctx.blackboard.read("ctf/flag").await
            && let Some(flag_val) = bb_entry
                .value
                .as_str()
                .or_else(|| bb_entry.value.get("flag").and_then(Value::as_str))
        {
            candidate = Some(CtfCandidateDeliverable {
                name: "ctf-flag".to_owned(),
                kind: "flag".to_owned(),
                value: flag_val.to_owned(),
                evidence_event_id: None,
                from_facts: Vec::new(),
            });
        }

        if let Some(cand) = candidate {
            let _vguard = verify_lock.lock().await;
            let (rec, _) = m04
                .record_deliverable(
                    base_ctx.blackboard.as_ref(),
                    DeliverableWriteRequest {
                        id: None,
                        name: cand.name.clone(),
                        kind: cand.kind.clone(),
                        value: cand.value.clone(),
                        evidence_event_id: cand
                            .evidence_event_id
                            .clone()
                            .or_else(|| sub.evidence_event_ids.first().cloned()),
                        from_facts: cand.from_facts.clone(),
                        author: AgentId::from_string(role_key),
                    },
                )
                .await?;

            let verified_rec = if let Some(verifier) = &options.ctf_deliverable_verifier {
                let outcome = verifier
                    .verify_candidate(
                        &cand,
                        &base_ctx.work_dir,
                        base_ctx.sandbox.as_ref(),
                        base_ctx.sandbox_handle.as_ref(),
                    )
                    .await?;
                if outcome.passed {
                    if let Some(eid) = outcome.verification_event_id {
                        m04.verify_deliverable_with_event(
                            base_ctx.blackboard.as_ref(),
                            base_ctx.event_log.as_ref(),
                            &rec.id,
                            &eid,
                        )
                        .await?
                    } else {
                        let mut updated = rec.clone();
                        updated.status = DeliverableStatus::Verified;
                        updated.verifier = Some(outcome.verifier);
                        updated.verification_detail = Some(outcome.detail);
                        updated.verified_at = Some(chrono::Utc::now());
                        let key = format!("{DELIVERABLE_KEY_PREFIX}{}", updated.id);
                        base_ctx
                            .blackboard
                            .write(BlackboardEntry::new(
                                key,
                                BlackboardLayer::Core,
                                BlackboardEntryKind::Finding,
                                serde_json::to_value(&updated)?,
                                updated.author.clone(),
                            ))
                            .await?;
                        cancel_token.cancel();
                        let _ = cancel_watch_tx.send(true);
                        updated
                    }
                } else {
                    rec
                }
            } else if let Some(ref cmd) = ctf_cmd {
                m04.verify_deliverable_with_command(
                    base_ctx.blackboard.as_ref(),
                    &rec.id,
                    cmd,
                    &base_ctx.work_dir,
                    base_ctx.sandbox.as_ref(),
                    base_ctx.sandbox_handle.as_ref(),
                )
                .await?
            } else if let Some(ref eid) = rec.evidence_event_id {
                m04.verify_deliverable_with_event(
                    base_ctx.blackboard.as_ref(),
                    base_ctx.event_log.as_ref(),
                    &rec.id,
                    eid,
                )
                .await?
            } else {
                rec
            };

            if verified_rec.status == DeliverableStatus::Verified {
                verified_deliverable = Some(verified_rec);
                short_circuited = true;
                cancel_token.cancel();
                let _ = cancel_watch_tx.send(true);
                subagent_outcomes.push(sub);
                worker_outcomes.push(w);
                join_set.abort_all();
                break;
            }
        }

        subagent_outcomes.push(sub);
        worker_outcomes.push(w);
    }

    let final_summary = match &verified_deliverable {
        Some(d) => format!(
            "CtfStrike short-circuited on M07-verified deliverable '{}' ({})",
            d.name, d.value
        ),
        None => "CtfStrike finished without a verified deliverable.".to_owned(),
    };

    Ok(RosterExecutionResult {
        preset: TeamRosterPreset::CtfStrike,
        worker_outcomes,
        subagent_outcomes,
        final_summary,
        falsification_report: None,
        surviving_findings: Vec::new(),
        verified_deliverable,
        short_circuited,
        serialized_due_to_429: serialized_429,
        total_usage,
    })
}
