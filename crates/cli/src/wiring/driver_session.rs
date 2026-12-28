//! Persistent conversational execution driver (`SessionDriver`).
//!
//! Serves `minimal`, `software-dev`, `general-collab-proposal`, `infinity`, and standard
//! interactive sessions that maintain continuous conversation history with `M05` dynamic
//! sliding-window compaction.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use qioqio_core::{
    AgentExecutor, AgentId, AgentRunOutcome, AgentTask, ChatMessage, ExecutionContext,
    ExecutorKindTag, TokenUsage, WorktreeMergeQueue,
};
use qioqio_profiles::{ProfileConfig, TopologyKind};
use serde_json::json;

use crate::mock_script::ScriptedMockLlm;
use crate::policy::{EventEnrichingSession, LlmTraceSink};
use crate::progress::ProgressReporter;

use super::acp_harness_bridge::AcpOuterLoopBridge;
use super::debate::run_coordinated_group_debate;
use super::exec_run::{effective_model_for_role, is_external_executor, make_agent_task};
use super::external_exec::execute_external_with_guards_and_bridge;
use super::orchestration::run_hybrid_orchestration;

/// Inputs required by [`SessionDriver::run`] to execute a persistent conversational session.
pub(crate) struct SessionDriverInput<'a, F>
where
    F: Fn(&str) -> Result<Arc<dyn AgentExecutor>>,
{
    pub profile: &'a ProfileConfig,
    pub prompt: &'a str,
    pub effective_default_role: &'a str,
    pub has_external_role: bool,
    pub untrusted_override: bool,
    pub restored_history: &'a [ChatMessage],
    pub role_executors: &'a BTreeMap<String, Arc<dyn AgentExecutor>>,
    pub ensure_role_executor: F,
    pub enriching_session: &'a Arc<EventEnrichingSession>,
    pub progress: &'a Arc<ProgressReporter>,
    pub base_ctx: &'a mut ExecutionContext,
    pub merge_queue: Option<&'a Arc<dyn WorktreeMergeQueue>>,
    pub mock_script: Option<&'a Arc<ScriptedMockLlm>>,
    pub llm_trace: &'a Arc<LlmTraceSink>,
    pub acp_outer_bridge: Option<&'a Arc<AcpOuterLoopBridge>>,
}

/// Returns `true` when `OrchestratorWorker` / `BlackboardSwarm` should execute the scenario's
/// external `default_role` directly (e.g. `zero-day-audit` / `code-audit` with
/// `default_role = "reviewer"` and `--set roles.reviewer.executor=acp:antigravity`) instead of
/// falling into `run_hybrid_orchestration` with un-overridden native `planner`/`worker` roles.
pub(crate) fn should_run_external_default_role_directly(
    profile: &ProfileConfig,
    effective_default_role: &str,
    mock_script: Option<&Arc<ScriptedMockLlm>>,
) -> bool {
    if matches!(effective_default_role, "planner" | "worker") {
        return false;
    }
    let default_is_external = profile
        .roles
        .get(effective_default_role)
        .is_some_and(|b| b.executor != ExecutorKindTag::Native);
    if !default_is_external {
        return false;
    }
    let planner_or_worker_external = ["planner", "worker"].into_iter().any(|r| {
        profile
            .roles
            .get(r)
            .is_some_and(|b| b.executor != ExecutorKindTag::Native)
    });
    if planner_or_worker_external {
        return false;
    }
    let mock_scripts_pw = mock_script
        .is_some_and(|s| s.initial_has_role("planner") || s.initial_has_role("worker"));
    !mock_scripts_pw
}

/// Conversational session driver supporting `Single`, `OrchestratorWorker`,
/// `BlackboardSwarm`, and `GroupDebate` topologies.
pub(crate) struct SessionDriver;

impl SessionDriver {
    pub(crate) async fn run<F>(input: SessionDriverInput<'_, F>) -> Result<AgentRunOutcome>
    where
        F: Fn(&str) -> Result<Arc<dyn AgentExecutor>> + Send + Sync,
    {
        let SessionDriverInput {
            profile,
            prompt,
            effective_default_role,
            has_external_role,
            untrusted_override,
            restored_history,
            role_executors,
            ensure_role_executor,
            enriching_session,
            progress,
            base_ctx,
            merge_queue,
            mock_script,
            llm_trace,
            acp_outer_bridge,
        } = input;

        let stamp_untrusted = |task: &mut AgentTask| {
            if untrusted_override {
                task.metadata.insert("untrusted_repo".to_owned(), json!(true));
            }
        };

        let outcome = match profile.scenario.topology {
            TopologyKind::Single => {
                let exec = ensure_role_executor(effective_default_role)?;
                enriching_session.set_current_role(effective_default_role);
                progress.emit_stage(
                    effective_default_role,
                    &exec.kind(),
                    effective_model_for_role(profile, effective_default_role).as_deref(),
                );
                base_ctx.agent_id = AgentId::from_string(effective_default_role.to_owned());
                let prompt_for_exec =
                    if is_external_executor(exec.as_ref()) && !restored_history.is_empty() {
                        crate::interactive::history::format_external_history_prompt(
                            restored_history,
                            prompt,
                        )
                    } else {
                        prompt.to_owned()
                    };
                let mut task =
                    make_agent_task(profile, effective_default_role, prompt_for_exec, None, false);
                if !is_external_executor(exec.as_ref())
                    && !restored_history.is_empty()
                    && let Ok(serialized) = serde_json::to_value(restored_history)
                {
                    task.metadata.insert(
                        qioqio_adapters::INITIAL_MESSAGES_METADATA_KEY.to_owned(),
                        serialized,
                    );
                }
                stamp_untrusted(&mut task);
                if is_external_executor(exec.as_ref()) {
                    execute_external_with_guards_and_bridge(
                        profile,
                        exec.as_ref(),
                        task,
                        base_ctx,
                        merge_queue,
                        true,
                        acp_outer_bridge,
                    )
                    .await?
                } else {
                    exec.execute(task, base_ctx).await?
                }
            }

            TopologyKind::OrchestratorWorker | TopologyKind::BlackboardSwarm => {
                if has_external_role
                    && !should_run_external_default_role_directly(
                        profile,
                        effective_default_role,
                        mock_script,
                    )
                {
                    let ext_prompt = if restored_history.is_empty() {
                        prompt.to_owned()
                    } else {
                        crate::interactive::history::format_external_history_prompt(
                            restored_history,
                            prompt,
                        )
                    };
                    run_hybrid_orchestration(
                        profile,
                        &ext_prompt,
                        role_executors,
                        &ensure_role_executor,
                        enriching_session,
                        progress,
                        base_ctx,
                        merge_queue,
                        mock_script,
                        Some(llm_trace),
                    )
                    .await?
                } else if mock_script.is_some_and(|s| {
                    s.initial_has_role("planner") && s.initial_has_role("worker")
                }) {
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
                    p_ctx.agent_id = AgentId::from_string("planner");
                    let mut p_task =
                        make_agent_task(profile, "planner", prompt.to_owned(), Some("plan"), true);
                    p_task
                        .metadata
                        .insert("skip_stop_verify".to_owned(), json!(true));
                    stamp_untrusted(&mut p_task);
                    let p_out = planner.execute(p_task, &p_ctx).await?;
                    total_usage.accumulate(&p_out.usage);
                    total_steps = total_steps.saturating_add(p_out.steps);
                    if !p_out.verified {
                        return Ok(p_out);
                    }

                    let worker = ensure_role_executor("worker")?;
                    enriching_session.set_current_role("worker");
                    progress.emit_stage(
                        "worker",
                        &worker.kind(),
                        effective_model_for_role(profile, "worker").as_deref(),
                    );
                    let mut w_ctx = base_ctx.clone();
                    w_ctx.agent_id = AgentId::from_string("worker");
                    let w_prompt = if p_out.final_output.is_empty() {
                        prompt.to_owned()
                    } else {
                        format!("{prompt}\n\nPlan:\n{}", p_out.final_output)
                    };
                    let mut w_task =
                        make_agent_task(profile, "worker", w_prompt, Some("execute"), false);
                    stamp_untrusted(&mut w_task);
                    let mut w_out = worker.execute(w_task, &w_ctx).await?;
                    total_usage.accumulate(&w_out.usage);
                    w_out.steps = total_steps.saturating_add(w_out.steps);
                    w_out.usage = total_usage;
                    w_out
                } else {
                    let exec = ensure_role_executor(effective_default_role)?;
                    enriching_session.set_current_role(effective_default_role);
                    progress.emit_stage(
                        effective_default_role,
                        &exec.kind(),
                        effective_model_for_role(profile, effective_default_role).as_deref(),
                    );
                    base_ctx.agent_id = AgentId::from_string(effective_default_role.to_owned());
                    let prompt_for_exec =
                        if is_external_executor(exec.as_ref()) && !restored_history.is_empty() {
                            crate::interactive::history::format_external_history_prompt(
                                restored_history,
                                prompt,
                            )
                        } else {
                            prompt.to_owned()
                        };
                    let mut task = make_agent_task(
                        profile,
                        effective_default_role,
                        prompt_for_exec,
                        None,
                        false,
                    );
                    if !is_external_executor(exec.as_ref())
                        && !restored_history.is_empty()
                        && let Ok(serialized) = serde_json::to_value(restored_history)
                    {
                        task.metadata.insert(
                            qioqio_adapters::INITIAL_MESSAGES_METADATA_KEY.to_owned(),
                            serialized,
                        );
                    }
                    stamp_untrusted(&mut task);
                    if is_external_executor(exec.as_ref()) {
                        execute_external_with_guards_and_bridge(
                            profile,
                            exec.as_ref(),
                            task,
                            base_ctx,
                            merge_queue,
                            true,
                            acp_outer_bridge,
                        )
                        .await?
                    } else {
                        exec.execute(task, base_ctx).await?
                    }
                }
            }

            TopologyKind::GroupDebate => {
                let has_debate_roles = mock_script.is_some_and(|s| {
                    s.initial_has_role("planner") && s.initial_has_role("worker")
                });
                if has_external_role {
                    run_hybrid_orchestration(
                        profile,
                        prompt,
                        role_executors,
                        &ensure_role_executor,
                        enriching_session,
                        progress,
                        base_ctx,
                        merge_queue,
                        mock_script,
                        Some(llm_trace),
                    )
                    .await?
                } else if has_debate_roles || (mock_script.is_none() && role_executors.len() >= 2) {
                    run_coordinated_group_debate(
                        profile,
                        prompt,
                        role_executors,
                        &ensure_role_executor,
                        enriching_session,
                        progress,
                        base_ctx,
                        mock_script,
                        Some(llm_trace),
                    )
                    .await?
                } else {
                    let exec = ensure_role_executor(effective_default_role)?;
                    enriching_session.set_current_role(effective_default_role);
                    progress.emit_stage(
                        effective_default_role,
                        &exec.kind(),
                        effective_model_for_role(profile, effective_default_role).as_deref(),
                    );
                    base_ctx.agent_id = AgentId::from_string(effective_default_role.to_owned());
                    let mut task = make_agent_task(
                        profile,
                        effective_default_role,
                        prompt.to_owned(),
                        None,
                        false,
                    );
                    stamp_untrusted(&mut task);
                    exec.execute(task, base_ctx).await?
                }
            }
        };

        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::should_run_external_default_role_directly;
    use qioqio_profiles::{CliOverrides, ProfileLoader, ProfileSource};

    #[test]
    fn blackboard_swarm_runs_overridden_default_reviewer_acp_directly() {
        let scenario = ProfileSource::inline(
            "zero_day_like",
            r#"
[scenario]
id = "zero-day-audit"
topology = "blackboard_swarm"
default_role = "reviewer"
"#,
        );
        let mut ov = CliOverrides::default();
        ov.apply_expr("roles.reviewer.executor=acp:antigravity")
            .unwrap();
        let profile = ProfileLoader::load(None, Some(&scenario), None, Some(&ov)).unwrap();
        assert!(should_run_external_default_role_directly(
            &profile, "reviewer", None
        ));

        // Adding an explicit external worker override preserves multi-role hybrid orchestration.
        let mut ov_hybrid = CliOverrides::default();
        ov_hybrid
            .apply_expr("roles.reviewer.executor=acp:antigravity")
            .unwrap();
        ov_hybrid
            .apply_expr("roles.worker.executor=acp:codex")
            .unwrap();
        let profile_hybrid =
            ProfileLoader::load(None, Some(&scenario), None, Some(&ov_hybrid)).unwrap();
        assert!(!should_run_external_default_role_directly(
            &profile_hybrid,
            "reviewer",
            None
        ));

        // When default_role is "worker" (e.g., software-dev) and reviewer is ACP, keep hybrid mode.
        let sw_scenario = ProfileSource::inline(
            "sw_like",
            r#"
[scenario]
id = "software-dev"
topology = "orchestrator_worker"
default_role = "worker"
"#,
        );
        let sw_profile = ProfileLoader::load(None, Some(&sw_scenario), None, Some(&ov)).unwrap();
        assert!(!should_run_external_default_role_directly(
            &sw_profile,
            "worker",
            None
        ));
    }
}
