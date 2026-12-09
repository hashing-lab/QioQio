use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, BlackboardEntry, BlackboardEntryKind, BlackboardLayer,
    BlackboardOp, EventEnvelope, EventPayload, ExecutionContext, ExecutorKind, ExecutorKindTag,
    IntentClaim, RunTermination, TokenUsage, WorktreeMergeQueue,
};
use qioqio_plugins::m04_state_blackboard::clamp_intent_lease_secs;
use qioqio_plugins::m08_clean_critic::{
    CleanCriticConfig, CleanCriticPlugin, CriticPanelMember, ReviewArtifact,
};
use qioqio_profiles::ProfileConfig;
use serde_json::{Value, json};

use crate::mock_script::ScriptedMockLlm;
use crate::policy::{EventEnrichingSession, LlmTraceSink, RubricNormalizingLlm, TracingLlmProvider};
use crate::progress::ProgressReporter;
use super::exec_run::{effective_model_for_role, is_external_executor, make_agent_task};
use super::external_exec::{
    execute_external_with_guards, finalize_external_sandbox, provision_external_sandbox,
    run_m07_for_external, validate_external_sandbox_policy,
};
use super::llm::build_llm_for_role;
use super::plugin_configs::build_m08_config;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_hybrid_orchestration(
    profile: &ProfileConfig,
    prompt: &str,
    role_executors: &BTreeMap<String, Arc<dyn AgentExecutor>>,
    ensure_role_executor: &(dyn Fn(&str) -> Result<Arc<dyn AgentExecutor>> + Send + Sync),
    enriching_session: &Arc<EventEnrichingSession>,
    progress: &ProgressReporter,
    base_ctx: &ExecutionContext,
    merge_queue: Option<&Arc<dyn WorktreeMergeQueue>>,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    llm_trace: Option<&Arc<LlmTraceSink>>,
) -> Result<AgentRunOutcome> {
    let mut total_usage = TokenUsage::default();
    let mut total_steps = 0usize;
    let mut planner_summary = String::new();

    for ext_role in ["planner", "worker", "reviewer"] {
        if profile
            .roles
            .get(ext_role)
            .is_some_and(|b| b.executor != ExecutorKindTag::Native)
        {
            let exec = ensure_role_executor(ext_role)?;
            let role_id = AgentId::from_string(ext_role);
            validate_external_sandbox_policy(
                profile,
                &base_ctx.workspace_root,
                &base_ctx.session,
                &role_id,
                ext_role,
                &exec.kind(),
            )
            .await?;
        }
    }

    let run_planner = profile
        .roles
        .get("planner")
        .is_some_and(|b| b.executor != ExecutorKindTag::Native)
        || mock_script
            .map(|s| s.has_unconsumed_role("planner"))
            .unwrap_or_else(|| role_executors.contains_key("planner"));

    if run_planner && let Ok(planner) = ensure_role_executor("planner") {
        enriching_session.set_current_role("planner");
        progress.emit_stage(
            "planner",
            &planner.kind(),
            effective_model_for_role(profile, "planner").as_deref(),
        );
        let mut p_ctx = base_ctx.clone();
        p_ctx.agent_id = AgentId::from_string("planner");
        let mut p_task = make_agent_task(profile, "planner", prompt.to_owned(), Some("plan"), true);
        p_task
            .metadata
            .insert("skip_stop_verify".to_owned(), json!(true));
        let p_out = if is_external_executor(planner.as_ref()) {
            execute_external_with_guards(
                profile,
                planner.as_ref(),
                p_task,
                &p_ctx,
                merge_queue,
                false,
            )
            .await?
        } else {
            planner.execute(p_task, &p_ctx).await?
        };
        total_usage.accumulate(&p_out.usage);
        total_steps = total_steps.saturating_add(p_out.steps);
        planner_summary = p_out.final_output.clone();

        base_ctx
            .blackboard
            .write(BlackboardEntry::new(
                "planner/plan",
                BlackboardLayer::Working,
                BlackboardEntryKind::Fact,
                json!({ "plan": planner_summary }),
                p_ctx.agent_id.clone(),
            ))
            .await?;
        base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                p_ctx.agent_id,
                planner.kind(),
                EventPayload::BlackboardMutation {
                    op: BlackboardOp::Write,
                    key: "planner/plan".to_owned(),
                    layer: BlackboardLayer::Working,
                    author: AgentId::from_string("planner"),
                },
            ))
            .await?;

        if !p_out.verified {
            return Ok(p_out);
        }
    }

    // Claim intent lock, execute worker (ACP / CLI / Native), release lock
    let worker = ensure_role_executor("worker")?;
    let worker_is_external = is_external_executor(worker.as_ref());
    enriching_session.set_current_role("worker");
    progress.emit_stage(
        "worker",
        &worker.kind(),
        effective_model_for_role(profile, "worker").as_deref(),
    );
    let worker_id = AgentId::from_string("worker");
    let mut w_ctx = base_ctx.clone();
    w_ctx.agent_id = worker_id.clone();

    let provisioned = if worker_is_external {
        validate_external_sandbox_policy(
            profile,
            &base_ctx.workspace_root,
            &base_ctx.session,
            &worker_id,
            "worker",
            &worker.kind(),
        )
        .await?;
        let prov =
            provision_external_sandbox(profile, base_ctx, &worker_id, &worker.kind()).await?;
        if let Some((_, handle)) = &prov {
            w_ctx.work_dir = handle.work_dir.clone();
            w_ctx.sandbox_handle = Some(handle.clone());
        }
        prov
    } else {
        None
    };

    let lock_key = "task/worker".to_owned();
    let lease_secs = clamp_intent_lease_secs(
        profile.plugins.config.m04_state_blackboard.default_lease_secs,
    );
    let claimed = match base_ctx
        .blackboard
        .claim_intent(IntentClaim::new(
            lock_key.clone(),
            worker_id.clone(),
            lease_secs,
            Some("hybrid worker execution".to_owned()),
        ))
        .await
    {
        Ok(c) => c,
        Err(err) => {
            if let Some((provider, handle)) = provisioned {
                let _ = provider.teardown(&handle).await;
            }
            return Err(err.into());
        }
    };
    if claimed
        && let Err(err) = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                worker_id.clone(),
                worker.kind(),
                EventPayload::BlackboardMutation {
                    op: BlackboardOp::ClaimIntent,
                    key: lock_key.clone(),
                    layer: BlackboardLayer::Working,
                    author: worker_id.clone(),
                },
            ))
            .await
    {
        let _ = base_ctx.blackboard.release_intent(&lock_key, &worker_id).await;
        if let Some((provider, handle)) = provisioned {
            let _ = provider.teardown(&handle).await;
        }
        return Err(err.into());
    }

    let w_task = make_agent_task(profile, "worker", prompt.to_owned(), Some("execute"), true);
    let w_res = worker.execute(w_task, &w_ctx).await;

    if claimed {
        let _ = base_ctx.blackboard.release_intent(&lock_key, &worker_id).await;
        let _ = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                worker_id.clone(),
                worker.kind(),
                EventPayload::BlackboardMutation {
                    op: BlackboardOp::ReleaseIntent,
                    key: lock_key,
                    layer: BlackboardLayer::Working,
                    author: worker_id.clone(),
                },
            ))
            .await;
    }

    let mut w_out = match w_res {
        Ok(out) => out,
        Err(err) => {
            if let Some((provider, handle)) = provisioned {
                let _ = provider.teardown(&handle).await;
            }
            return Err(err.into());
        }
    };
    total_usage.accumulate(&w_out.usage);
    total_steps = total_steps.saturating_add(w_out.steps);

    if worker_is_external && w_out.verified
        && let Err(err) = run_m07_for_external(profile, &w_ctx, &mut w_out).await
    {
        if let Some((provider, handle)) = provisioned {
            let _ = provider.teardown(&handle).await;
        }
        return Err(err);
    }

    if !w_out.verified {
        finalize_external_sandbox(
            profile,
            &base_ctx.workspace_root,
            merge_queue,
            provisioned,
            &mut w_out,
        )
        .await?;
        w_out.steps = total_steps;
        w_out.usage = total_usage;
        w_out.head_event_id = base_ctx.session.head_event().await?;
        return Ok(w_out);
    }

    // Reviewer step: honor external ACP / GenericCli reviewer if configured; otherwise run native CleanCritic in live runs (when m08_clean_critic is enabled) or when a mock reviewer turn is present.
    let reviewer_is_external = profile
        .roles
        .get("reviewer")
        .is_some_and(|b| b.executor != ExecutorKindTag::Native);
    let mut provisioned = provisioned;
    if reviewer_is_external {
        let reviewer = match ensure_role_executor("reviewer") {
            Ok(exec) => exec,
            Err(err) => {
                if let Some((provider, handle)) = provisioned.take() {
                    let _ = provider.teardown(&handle).await;
                }
                return Err(err);
            }
        };
        enriching_session.set_current_role("reviewer");
        progress.emit_stage(
            "reviewer",
            &reviewer.kind(),
            effective_model_for_role(profile, "reviewer").as_deref(),
        );
        let anonymize = profile.plugins.config.m08_clean_critic.anonymize_author;
        let rev_prompt = build_external_review_prompt(
            prompt,
            &planner_summary,
            &w_out.final_output,
            anonymize,
        );
        let mut rev_task =
            make_agent_task(profile, "reviewer", rev_prompt, Some("review"), true);
        rev_task
            .metadata
            .insert("skip_stop_verify".to_owned(), json!(true));
        let rev_out = if provisioned.is_some() {
            let mut r_ctx = w_ctx.clone();
            r_ctx.agent_id = AgentId::from_string("reviewer");
            if let Err(err) = validate_external_sandbox_policy(
                profile,
                &base_ctx.workspace_root,
                &base_ctx.session,
                &r_ctx.agent_id,
                "reviewer",
                &reviewer.kind(),
            )
            .await
            {
                if let Some((provider, handle)) = provisioned.take() {
                    let _ = provider.teardown(&handle).await;
                }
                return Err(err);
            }
            match reviewer.execute(rev_task, &r_ctx).await {
                Ok(out) => out,
                Err(err) => {
                    if let Some((provider, handle)) = provisioned.take() {
                        let _ = provider.teardown(&handle).await;
                    }
                    return Err(err.into());
                }
            }
        } else {
            let mut r_ctx = base_ctx.clone();
            r_ctx.agent_id = AgentId::from_string("reviewer");
            execute_external_with_guards(
                profile,
                reviewer.as_ref(),
                rev_task,
                &r_ctx,
                merge_queue,
                false,
            )
            .await?
        };
        total_usage.accumulate(&rev_out.usage);
        total_steps = total_steps.saturating_add(rev_out.steps);
        let passed = external_reviewer_passed(&rev_out);
        if let Err(err) = base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("reviewer"),
                reviewer.kind(),
                EventPayload::VerificationResult {
                    verifier: format!("external_reviewer:{}", reviewer.id()),
                    passed,
                    summary: format!(
                        "External reviewer ({}) completed: passed={passed}",
                        reviewer.kind()
                    ),
                    diagnostics: if passed {
                        Vec::new()
                    } else {
                        vec![rev_out.final_output.clone()]
                    },
                },
            ))
            .await
        {
            if let Some((provider, handle)) = provisioned.take() {
                let _ = provider.teardown(&handle).await;
            }
            return Err(err.into());
        }
        if !passed {
            w_out.verified = false;
            w_out.termination = if matches!(rev_out.termination, RunTermination::Completed) {
                RunTermination::Blocked {
                    reason: format!("External reviewer ({}) rejected submission", reviewer.id()),
                }
            } else {
                rev_out.termination
            };
        }
    } else {
        let run_reviewer =
            should_run_hybrid_native_reviewer(profile, role_executors, mock_script);
        if run_reviewer && let Ok(reviewer_llm) = build_llm_for_role(profile, "reviewer", mock_script) {
            progress.emit_stage(
                "reviewer",
                &ExecutorKind::Native,
                effective_model_for_role(profile, "reviewer").as_deref(),
            );
            let critic_cfg = CleanCriticConfig {
                verify_on_stop: false,
                ..build_m08_config(profile)
            };
            let panel = vec![CriticPanelMember {
                critic_id: "hybrid-reviewer".to_owned(),
                model: profile
                    .roles
                    .get("reviewer")
                    .and_then(|r| r.model.clone())
                    .unwrap_or_else(|| profile.model.default_model.clone()),
                provider: Arc::new(RubricNormalizingLlm::new(
                    TracingLlmProvider::wrap_optional(reviewer_llm, "reviewer", llm_trace),
                )),
                reasoning_effort: profile
                    .roles
                    .get("reviewer")
                    .and_then(|r| r.reasoning_effort)
                    .or(profile.model.reasoning_effort)
                    .or(Some(qioqio_core::ReasoningEffort::High)),
            }];
            let critic = CleanCriticPlugin::new(critic_cfg, panel);
            let artifact = ReviewArtifact {
                candidate_key: "worker".to_owned(),
                task_prompt: prompt.to_owned(),
                submission_text: w_out.final_output.clone(),
                evidence_excerpts: vec![planner_summary],
                author_id: Some("worker".to_owned()),
                author_model: None,
            };
            let report = match critic.review_single(&artifact, &w_ctx.work_dir).await {
                Ok(r) => r,
                Err(err) => {
                    if let Some((provider, handle)) = provisioned.take() {
                        let _ = provider.teardown(&handle).await;
                    }
                    return Err(err.into());
                }
            };
            let passed = report.majority_passed;
            if let Err(err) = base_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string("reviewer"),
                    ExecutorKind::Native,
                    EventPayload::VerificationResult {
                        verifier: "m08_clean_critic".to_owned(),
                        passed,
                        summary: format!(
                            "Hybrid clean_critic review: majority_passed={passed}"
                        ),
                        diagnostics: report
                            .minority_dissents
                            .iter()
                            .map(|d| d.rationale.clone())
                            .collect(),
                    },
                ))
                .await
            {
                if let Some((provider, handle)) = provisioned.take() {
                    let _ = provider.teardown(&handle).await;
                }
                return Err(err.into());
            }
            if !passed {
                w_out.verified = false;
                w_out.termination = RunTermination::Blocked {
                    reason: "CleanCritic rejected worker submission".to_owned(),
                };
            }
            total_steps = total_steps.saturating_add(1);
        }
    }

    finalize_external_sandbox(
        profile,
        &base_ctx.workspace_root,
        merge_queue,
        provisioned,
        &mut w_out,
    )
    .await?;

    w_out.steps = total_steps;
    w_out.usage = total_usage;
    w_out.head_event_id = base_ctx.session.head_event().await?;
    Ok(w_out)
}

pub(crate) fn should_run_hybrid_native_reviewer(
    profile: &ProfileConfig,
    role_executors: &BTreeMap<String, Arc<dyn AgentExecutor>>,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> bool {
    match mock_script {
        Some(script) => script.has_unconsumed_role("reviewer"),
        None => {
            profile
                .plugins
                .effective_enabled()
                .iter()
                .any(|p| p == "m08_clean_critic")
                && role_executors.contains_key("reviewer")
        }
    }
}

fn build_external_review_prompt(
    task_prompt: &str,
    planner_summary: &str,
    worker_output: &str,
    anonymize_author: bool,
) -> String {
    let label = if anonymize_author {
        "Candidate Submission"
    } else {
        "Worker Submission"
    };
    if planner_summary.trim().is_empty() {
        format!("Review the following submission for task:\n{task_prompt}\n\n{label}:\n{worker_output}")
    } else {
        format!(
            "Review the following submission for task:\n{task_prompt}\n\nPlan Context:\n{planner_summary}\n\n{label}:\n{worker_output}"
        )
    }
}

fn external_reviewer_passed(outcome: &AgentRunOutcome) -> bool {
    if !outcome.verified {
        return false;
    }
    if let Ok(val) = serde_json::from_str::<Value>(outcome.final_output.trim()) {
        if val.get("passed").and_then(Value::as_bool) == Some(false) {
            return false;
        }
        if let Some(verdict) = val.get("verdict").and_then(Value::as_str)
            && matches!(
                verdict.trim().to_ascii_lowercase().as_str(),
                "fail" | "failed" | "reject" | "rejected" | "block" | "blocked"
            )
        {
            return false;
        }
    }
    true
}
