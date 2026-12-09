use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, BlackboardEntry, BlackboardEntryKind, BlackboardLayer,
    BlackboardOp, EventEnvelope, EventPayload, ExecutionContext, ExecutorKind, RunTermination,
    TaskId, TokenUsage,
};
use qioqio_plugins::m08_clean_critic::{
    CleanCriticConfig, CleanCriticPlugin, CriticPanelMember, ReviewArtifact,
};
use qioqio_profiles::ProfileConfig;
use serde_json::json;

use crate::mock_script::ScriptedMockLlm;
use crate::policy::{EventEnrichingSession, LlmTraceSink, RubricNormalizingLlm, TracingLlmProvider};
use crate::progress::ProgressReporter;
use super::exec_run::{effective_model_for_role, make_agent_task};
use super::llm::build_llm_for_role;
use super::plugin_configs::build_m08_config;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_coordinated_group_debate(
    profile: &ProfileConfig,
    prompt: &str,
    _role_executors: &BTreeMap<String, Arc<dyn AgentExecutor>>,
    ensure_role_executor: &(dyn Fn(&str) -> Result<Arc<dyn AgentExecutor>> + Send + Sync),
    enriching_session: &Arc<EventEnrichingSession>,
    progress: &ProgressReporter,
    base_ctx: &ExecutionContext,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
    llm_trace: Option<&Arc<LlmTraceSink>>,
) -> Result<AgentRunOutcome> {
    let mut total_usage = TokenUsage::default();
    let mut total_steps = 0usize;

    let planner = ensure_role_executor("planner")?;
    enriching_session.set_current_role("planner");
    progress.emit_stage(
        "planner",
        &planner.kind(),
        effective_model_for_role(profile, "planner").as_deref(),
    );
    let mut p_ctx = base_ctx.clone();
    p_ctx.agent_id = AgentId::from_string("debater-planner");
    let p_task = make_agent_task(profile, "planner", prompt.to_owned(), Some("plan"), true);
    let p_out = planner.execute(p_task, &p_ctx).await?;
    total_usage.accumulate(&p_out.usage);
    total_steps = total_steps.saturating_add(p_out.steps);

    let worker = ensure_role_executor("worker")?;
    enriching_session.set_current_role("worker");
    progress.emit_stage(
        "worker",
        &worker.kind(),
        effective_model_for_role(profile, "worker").as_deref(),
    );
    let mut w_ctx = base_ctx.clone();
    w_ctx.agent_id = AgentId::from_string("debater-worker");
    let w_task = make_agent_task(profile, "worker", prompt.to_owned(), Some("execute"), true);
    let w_out = worker.execute(w_task, &w_ctx).await?;
    total_usage.accumulate(&w_out.usage);
    total_steps = total_steps.saturating_add(w_out.steps);

    let mut verified = p_out.verified && w_out.verified;
    let mut combined_output = format!(
        "Debater A:\n{}\n\nDebater B:\n{}",
        p_out.final_output, w_out.final_output
    );

    let has_reviewer = mock_script
        .map(|s| s.has_unconsumed_role("reviewer"))
        .unwrap_or(true);
    if has_reviewer && let Ok(reviewer_llm) = build_llm_for_role(profile, "reviewer", mock_script) {
        let critic_cfg = CleanCriticConfig {
            verify_on_stop: false,
            ..build_m08_config(profile)
        };
        let panel = vec![CriticPanelMember {
            critic_id: "debate-critic".to_owned(),
            model: profile
                .roles
                .get("reviewer")
                .and_then(|r| r.model.clone())
                .unwrap_or_else(|| profile.model.default_model.clone()),
            provider: Arc::new(RubricNormalizingLlm::new(
                TracingLlmProvider::wrap_optional(reviewer_llm, "reviewer", llm_trace),
            )),
            reasoning_effort: Some(qioqio_core::ReasoningEffort::High),
        }];
        let critic = CleanCriticPlugin::new(critic_cfg, panel);
        let artifacts = vec![
            ReviewArtifact {
                candidate_key: "planner".to_owned(),
                task_prompt: prompt.to_owned(),
                submission_text: p_out.final_output.clone(),
                evidence_excerpts: Vec::new(),
                author_id: Some("debater-planner".to_owned()),
                author_model: None,
            },
            ReviewArtifact {
                candidate_key: "worker".to_owned(),
                task_prompt: prompt.to_owned(),
                submission_text: w_out.final_output.clone(),
                evidence_excerpts: Vec::new(),
                author_id: Some("debater-worker".to_owned()),
                author_model: None,
            },
        ];
        // Note: if mock script has only 1 reviewer turn, review_single on the merged synthesis
        // keeps MockScript from exhausting on the 2nd candidate!
        let remaining_rev = mock_script
            .map(|s| s.has_unconsumed_role("reviewer"))
            .unwrap_or(false);
        let report = if remaining_rev && mock_script.is_some() {
            let merged = ReviewArtifact {
                candidate_key: "synthesized_debate".to_owned(),
                task_prompt: prompt.to_owned(),
                submission_text: combined_output.clone(),
                evidence_excerpts: Vec::new(),
                author_id: Some("debate-participants".to_owned()),
                author_model: None,
            };
            critic.review_single(&merged, &base_ctx.work_dir).await?
        } else {
            critic.review_panel(&artifacts, &base_ctx.work_dir).await?
        };
        verified = verified && report.majority_passed;
        let dissents: Vec<String> = report
            .minority_dissents
            .iter()
            .map(|d| format!("{}: {}", d.critic_label, d.rationale))
            .collect();
        if !dissents.is_empty() {
            base_ctx
                .blackboard
                .write(BlackboardEntry::new(
                    "debate/minority_dissent",
                    BlackboardLayer::Working,
                    BlackboardEntryKind::Finding,
                    json!(dissents),
                    AgentId::from_string("reviewer"),
                ))
                .await?;
            base_ctx
                .session
                .append_event(EventEnvelope::new(
                    None,
                    AgentId::from_string("reviewer"),
                    ExecutorKind::Native,
                    EventPayload::BlackboardMutation {
                        op: BlackboardOp::Write,
                        key: "debate/minority_dissent".to_owned(),
                        layer: BlackboardLayer::Working,
                        author: AgentId::from_string("reviewer"),
                    },
                ))
                .await?;
        }
        base_ctx
            .session
            .append_event(EventEnvelope::new(
                None,
                AgentId::from_string("reviewer"),
                ExecutorKind::Native,
                EventPayload::VerificationResult {
                    verifier: "m08_clean_critic".to_owned(),
                    passed: report.majority_passed,
                    summary: format!(
                        "GroupDebate review: majority_passed={}, dissents={}",
                        report.majority_passed,
                        report.minority_dissents.len()
                    ),
                    diagnostics: dissents.clone(),
                },
            ))
            .await?;
        combined_output = format!(
            "{combined_output}\n\nSynthesis:\n{}",
            report
                .candidate_scores
                .first()
                .map(|c| c.summary.as_str())
                .unwrap_or("completed")
        );
        total_steps = total_steps.saturating_add(1);
    }

    let head_event_id = base_ctx.session.head_event().await?;
    Ok(AgentRunOutcome {
        task_id: TaskId::new(),
        agent_id: AgentId::from_string("group-debate"),
        executor_kind: ExecutorKind::Native,
        final_output: combined_output,
        steps: total_steps,
        usage: total_usage,
        head_event_id,
        verified,
        termination: if verified {
            RunTermination::Completed
        } else {
            RunTermination::Blocked {
                reason: "GroupDebate verification failed".to_owned(),
            }
        },
    })
}
