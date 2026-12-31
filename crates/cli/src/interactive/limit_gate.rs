use std::sync::Arc;

use anyhow::Result;
use qioqio_core::{
    AgentExecutor, AgentRunOutcome, AgentTask, BudgetLimits, ChatMessage, CoreError,
    ExecutionContext, RunTermination, TokenUsage,
};
use qioqio_plugins::m10_safety_guard::{
    AskUserRequest, BUDGET_OVERRIDE_APPROVAL_PREFIX, USER_DECLINED_BUDGET_PREFIX,
    extend_step_limit, extend_token_limit, extend_wall_limit,
};
use serde_json::json;

use crate::interactive::history::rebuild_messages_from_lineage;
use crate::interactive::turn_exec::{TurnRuntime, build_turn_task};

async fn rebuild_latest_history_for_continuation(ctx: &ExecutionContext) -> Vec<ChatMessage> {
    let head = match ctx.event_log.head().await {
        Ok(Some(h)) => h,
        _ => return Vec::new(),
    };
    let Ok(lineage) = ctx.event_log.lineage(&head).await else {
        return Vec::new();
    };
    let pinned = ctx.session.pinned_constraints().await;
    rebuild_messages_from_lineage(&lineage, &pinned)
}

fn is_already_user_declined_reason(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    reason.starts_with(USER_DECLINED_BUDGET_PREFIX)
        || lower.contains("user declined")
        || lower.contains("user rejected")
        || lower.contains("denied by user")
        || lower.contains("cancelled by user")
        || lower.contains("fail-closed:")
}

enum BudgetDimension {
    Steps,
    Tokens,
    WallSecs,
}

fn classify_budget_dimension(
    reason: &str,
    limits: BudgetLimits,
    usage: qioqio_core::BudgetUsage,
) -> BudgetDimension {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("wall") || lower.contains("timeout") {
        BudgetDimension::WallSecs
    } else if lower.contains("token") {
        BudgetDimension::Tokens
    } else if lower.contains("step") {
        BudgetDimension::Steps
    } else if limits.max_wall_secs > 0 && usage.elapsed_secs >= limits.max_wall_secs {
        BudgetDimension::WallSecs
    } else if limits.max_tokens > 0 && usage.total_tokens >= limits.max_tokens {
        BudgetDimension::Tokens
    } else {
        BudgetDimension::Steps
    }
}

async fn wait_cancelled(ctx: &ExecutionContext) {
    let Some(mut rx) = ctx.cancel_rx.clone() else {
        std::future::pending::<()>().await;
        return;
    };
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn ask_user_cancellable(
    rt: &TurnRuntime,
    ctx: &ExecutionContext,
    req: AskUserRequest,
) -> Result<qioqio_plugins::m10_safety_guard::AskUserResponse> {
    tokio::select! {
        biased;
        _ = wait_cancelled(ctx) => Err(CoreError::Cancelled.into()),
        res = rt.hitl.ask_user(req) => Ok(res?),
    }
}

async fn prompt_budget_limit_gate(
    rt: &TurnRuntime,
    ctx: &ExecutionContext,
    reason: &str,
) -> Result<Option<BudgetLimits>> {
    let mut limits = ctx.session.budget_limits().await;
    let usage = ctx.session.budget_usage().await;
    let dim = classify_budget_dimension(reason, limits, usage);
    let (opt_extend, opt_unlimited, next_val) = match dim {
        BudgetDimension::Steps => {
            let next = extend_step_limit(limits.max_steps, usage.steps);
            (
                format!("1) Extend limit to {next} steps and continue"),
                "2) Remove step limit for this session".to_owned(),
                next as u64,
            )
        }
        BudgetDimension::Tokens => {
            let next = extend_token_limit(limits.max_tokens, usage.total_tokens);
            (
                format!("1) Extend limit to {next} tokens and continue"),
                "2) Remove token limit for this session".to_owned(),
                next,
            )
        }
        BudgetDimension::WallSecs => {
            let next = extend_wall_limit(limits.max_wall_secs, usage.elapsed_secs);
            (
                format!("1) Extend limit to {next}s and continue"),
                "2) Remove time limit for this session".to_owned(),
                next,
            )
        }
    };
    let opt_stop = "3) Stop and report progress".to_owned();
    let resp = ask_user_cancellable(
        rt,
        ctx,
        AskUserRequest {
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            question: format!(
                "{BUDGET_OVERRIDE_APPROVAL_PREFIX}{reason} (usage: {} steps, {} tokens, {}s). How would you like to proceed?",
                usage.steps, usage.total_tokens, usage.elapsed_secs
            ),
            options: vec![opt_extend.clone(), opt_unlimited, opt_stop],
            default_option: Some(opt_extend),
            multi_select: false,
            high_risk: true,
        },
    )
    .await?;
    if !resp.answered {
        return Ok(None);
    }
    let answer = resp.answer.trim().to_ascii_lowercase();
    let updated_val = if answer.starts_with('1') || answer.contains("extend") {
        next_val
    } else if answer.starts_with('2') || answer.contains("remove") {
        0
    } else {
        return Ok(None);
    };
    match dim {
        BudgetDimension::Steps => {
            limits.max_steps = usize::try_from(updated_val).unwrap_or(usize::MAX);
        }
        BudgetDimension::Tokens => {
            limits.max_tokens = updated_val;
        }
        BudgetDimension::WallSecs => {
            limits.max_wall_secs = updated_val;
        }
    }
    ctx.session.set_budget_limits(limits).await?;
    if let Some(guard) = &rt.safety_guard {
        match dim {
            BudgetDimension::Steps => {
                guard
                    .override_session_budget(&ctx.session_id, Some(limits.max_steps), None)
                    .await;
            }
            BudgetDimension::Tokens => {
                guard
                    .override_session_budget(&ctx.session_id, None, Some(limits.max_tokens))
                    .await;
            }
            BudgetDimension::WallSecs => {}
        }
    }
    Ok(Some(limits))
}

/// Interactive turn execution wrapper: prevents silent stops on soft execution limits
/// (`BudgetExceeded`, `MaxStopRetriesExceeded`, and non-user-declined `HookBlocked`) by
/// pausing with a high-risk HITL approval card and seamlessly continuing in-place when
/// approved.
pub(crate) async fn run_native_turn_with_limit_gate(
    rt: &TurnRuntime,
    exec: &Arc<dyn AgentExecutor>,
    role: &str,
    mut current_task: AgentTask,
    ctx: &ExecutionContext,
) -> Result<AgentRunOutcome> {
    if !rt.interactive_limit_gate {
        return Ok(exec.execute(current_task, ctx).await?);
    }

    let mut total_steps = 0usize;
    let mut total_usage = TokenUsage::default();
    let mut last_hook_block_sig: Option<String> = None;

    loop {
        match exec.execute(current_task.clone(), ctx).await {
            Ok(mut outcome) => {
                total_steps = total_steps.saturating_add(outcome.steps);
                total_usage.accumulate(&outcome.usage);
                outcome.steps = total_steps;
                outcome.usage = total_usage;

                match &outcome.termination {
                    RunTermination::BudgetExceeded { reason }
                        if !is_already_user_declined_reason(reason) =>
                    {
                        if let Some(updated_limits) =
                            prompt_budget_limit_gate(rt, ctx, reason).await?
                        {
                            let latest_history = rebuild_latest_history_for_continuation(ctx).await;
                            current_task = build_turn_task(
                                rt,
                                role,
                                "[System] The operator approved extending the session limit. Continue directly from your prior progress and complete the task.".to_owned(),
                                true,
                                false,
                                &latest_history,
                            );
                            current_task.budget = updated_limits;
                            continue;
                        }
                        return Ok(outcome);
                    }
                    RunTermination::MaxStopRetriesExceeded {
                        retries,
                        last_feedback,
                    } => {
                        let opt_retry = "1) Grant another verification pass and continue".to_owned();
                        let opt_bypass =
                            "2) Accept current output and bypass stop verification".to_owned();
                        let opt_stop = "3) Stop and report current progress".to_owned();
                        let resp = ask_user_cancellable(
                            rt,
                            ctx,
                            AskUserRequest {
                                session_id: ctx.session_id.clone(),
                                agent_id: ctx.agent_id.clone(),
                                question: format!(
                                    "{BUDGET_OVERRIDE_APPROVAL_PREFIX}stop verification retry cap ({retries}) reached. Latest feedback: {last_feedback}. How would you like to proceed?"
                                ),
                                options: vec![opt_retry.clone(), opt_bypass, opt_stop],
                                default_option: Some(opt_retry),
                                multi_select: false,
                                high_risk: true,
                            },
                        )
                        .await?;
                        if !resp.answered {
                            return Ok(outcome);
                        }
                        let answer = resp.answer.trim().to_ascii_lowercase();
                        if answer.starts_with('1') || answer.contains("grant") {
                            let latest_history = rebuild_latest_history_for_continuation(ctx).await;
                            current_task = build_turn_task(
                                rt,
                                role,
                                format!(
                                    "[System] The operator granted another verification pass. Address the remaining verification feedback and complete the task: {last_feedback}"
                                ),
                                true,
                                false,
                                &latest_history,
                            );
                            current_task.budget = ctx.session.budget_limits().await;
                            continue;
                        } else if answer.starts_with('2') || answer.contains("bypass") {
                            if outcome.final_output.trim().is_empty() {
                                let latest_history =
                                    rebuild_latest_history_for_continuation(ctx).await;
                                current_task = build_turn_task(
                                    rt,
                                    role,
                                    "[System] The operator bypassed stop verification for this turn. Present your clear final answer based on current results.".to_owned(),
                                    true,
                                    false,
                                    &latest_history,
                                );
                                current_task.budget = ctx.session.budget_limits().await;
                                current_task
                                    .metadata
                                    .insert("skip_stop_verify".to_owned(), json!(true));
                                continue;
                            }
                            outcome.verified = true;
                            outcome.termination = RunTermination::Completed;
                            return Ok(outcome);
                        }
                        return Ok(outcome);
                    }
                    _ => return Ok(outcome),
                }
            }
            Err(CoreError::BudgetExceeded(reason)) if !is_already_user_declined_reason(&reason) => {
                if let Some(updated_limits) = prompt_budget_limit_gate(rt, ctx, &reason).await? {
                    let latest_history = rebuild_latest_history_for_continuation(ctx).await;
                    current_task = build_turn_task(
                        rt,
                        role,
                        "[System] The operator approved extending the session limit. Continue directly from your prior progress and complete the task.".to_owned(),
                        true,
                        false,
                        &latest_history,
                    );
                    current_task.budget = updated_limits;
                    continue;
                }
                return Err(CoreError::BudgetExceeded(reason).into());
            }
            Err(CoreError::HookBlocked {
                stage,
                plugin_id,
                reason,
            }) if plugin_id != qioqio_plugins::m10_safety_guard::PLUGIN_ID
                && !is_already_user_declined_reason(&reason) => {
                let sig = format!("{stage:?}:{plugin_id}:{reason}");
                if last_hook_block_sig.as_deref() == Some(sig.as_str()) {
                    return Err(CoreError::HookBlocked {
                        stage,
                        plugin_id,
                        reason,
                    }
                    .into());
                }
                last_hook_block_sig = Some(sig);
                let opt_continue = "1) Retry and continue".to_owned();
                let opt_stop = "2) Stop and report progress".to_owned();
                let resp = ask_user_cancellable(
                    rt,
                    ctx,
                    AskUserRequest {
                        session_id: ctx.session_id.clone(),
                        agent_id: ctx.agent_id.clone(),
                        question: format!(
                            "{BUDGET_OVERRIDE_APPROVAL_PREFIX}guard '{plugin_id}' paused execution ({reason}). How would you like to proceed?"
                        ),
                        options: vec![opt_continue.clone(), opt_stop],
                        default_option: Some(opt_continue),
                        multi_select: false,
                        high_risk: true,
                    },
                )
                .await?;
                let answer = resp.answer.trim().to_ascii_lowercase();
                if resp.answered && (answer.starts_with('1') || answer.contains("retry")) {
                    let latest_history = rebuild_latest_history_for_continuation(ctx).await;
                    current_task = build_turn_task(
                        rt,
                        role,
                        format!(
                            "[System] The operator chose to continue after guard '{plugin_id}' paused ({reason}). Adjust your approach if needed and continue."
                        ),
                        true,
                        false,
                        &latest_history,
                    );
                    current_task.budget = ctx.session.budget_limits().await;
                    continue;
                }
                return Err(CoreError::HookBlocked {
                    stage,
                    plugin_id,
                    reason,
                }
                .into());
            }
            Err(err) => return Err(err.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex as StdMutex;

    use async_trait::async_trait;
    use qioqio_core::{
        AgentCapabilities, AgentId, CoreResult, DefaultSessionState, ExecutorKind,
        InMemoryBlackboardStore, InMemoryEventLog, SessionId, SessionState, TaskId,
    };
    use qioqio_plugins::m10_safety_guard::{
        ApprovalRequest, ApprovalResponse, AskUserResponse, HitlApprover, SafetyGuardConfig,
        SafetyGuardPlugin,
    };

    use super::*;
    use crate::interactive::hosted_state::constrain_hosted_profile_with_overrides;
    use crate::policy::{EventEnrichingSession, LlmTraceSink};
    use crate::wiring::{load_effective_profile, resolve_profiles_dir};

    struct TempWs(PathBuf);

    impl TempWs {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "qioqio_limit_gate_{label}_{}_{}",
                std::process::id(),
                SessionId::new()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempWs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct ScriptedAskHitl {
        answers: StdMutex<Vec<AskUserResponse>>,
        questions: StdMutex<Vec<String>>,
    }

    impl ScriptedAskHitl {
        fn new(answers: Vec<AskUserResponse>) -> Self {
            Self {
                answers: StdMutex::new(answers),
                questions: StdMutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl HitlApprover for ScriptedAskHitl {
        async fn request_approval(&self, _req: ApprovalRequest) -> CoreResult<ApprovalResponse> {
            Ok(ApprovalResponse {
                approved: true,
                note: None,
            })
        }

        async fn ask_user(&self, req: AskUserRequest) -> CoreResult<AskUserResponse> {
            assert!(
                req.high_risk,
                "limit-override cards must always be high_risk so Auto mode never auto-skips"
            );
            assert!(req.question.starts_with(BUDGET_OVERRIDE_APPROVAL_PREFIX));
            self.questions.lock().unwrap().push(req.question);
            let mut g = self.answers.lock().unwrap();
            if g.is_empty() {
                Ok(AskUserResponse {
                    answered: false,
                    answer: String::new(),
                })
            } else {
                Ok(g.remove(0))
            }
        }
    }

    struct ScriptedExecutor {
        caps: AgentCapabilities,
        outcomes: StdMutex<Vec<CoreResult<AgentRunOutcome>>>,
        seen_budgets: StdMutex<Vec<BudgetLimits>>,
    }

    impl ScriptedExecutor {
        fn new(outcomes: Vec<CoreResult<AgentRunOutcome>>) -> Self {
            Self {
                caps: AgentCapabilities {
                    executor_kind: ExecutorKind::Native,
                    supports_mcp: false,
                    supports_streaming: false,
                    supports_blackboard: false,
                    supports_cancel: true,
                    declared_tools: Vec::new(),
                    supported_roles: vec!["worker".to_owned()],
                },
                outcomes: StdMutex::new(outcomes),
                seen_budgets: StdMutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl AgentExecutor for ScriptedExecutor {
        fn id(&self) -> &str {
            "scripted-test"
        }
        fn kind(&self) -> ExecutorKind {
            ExecutorKind::Native
        }
        fn capabilities(&self) -> &AgentCapabilities {
            &self.caps
        }
        async fn execute(
            &self,
            task: AgentTask,
            _ctx: &ExecutionContext,
        ) -> CoreResult<AgentRunOutcome> {
            self.seen_budgets.lock().unwrap().push(task.budget);
            let mut g = self.outcomes.lock().unwrap();
            g.remove(0)
        }
        async fn cancel(&self, _task_id: &TaskId) -> CoreResult<()> {
            Ok(())
        }
    }

    fn make_runtime(
        ws: &std::path::Path,
        hitl: Arc<dyn HitlApprover>,
        budget: BudgetLimits,
    ) -> (TurnRuntime, ExecutionContext) {
        let mut profile = qioqio_profiles::ProfileConfig::default();
        profile.safety.budget.max_steps = budget.max_steps;
        profile.safety.budget.max_tokens = budget.max_tokens;
        profile.safety.budget.max_wall_secs = budget.max_wall_secs;
        let log = Arc::new(InMemoryEventLog::new());
        let base_session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            budget,
            Vec::new(),
        ));
        let enriching_session =
            Arc::new(EventEnrichingSession::new(base_session, &profile, "worker", Vec::new()));
        let session: Arc<dyn SessionState> = enriching_session.clone();
        let ctx = ExecutionContext {
            session_id: session.session_id().clone(),
            agent_id: AgentId::from_string("worker"),
            workspace_root: ws.to_path_buf(),
            work_dir: ws.to_path_buf(),
            session,
            event_log: log,
            blackboard: Arc::new(InMemoryBlackboardStore::new()),
            sandbox: None,
            sandbox_handle: None,
            plugin_manager: None,
            tool_registry: None,
            blackboard_path: None,
            env: BTreeMap::new(),
            cancel_rx: None,
        };
        let safety_guard = Arc::new(SafetyGuardPlugin::new(
            SafetyGuardConfig {
                escalate_policy_blocks_to_hitl: true,
                max_steps_override: (budget.max_steps > 0).then_some(budget.max_steps),
                max_tokens_override: (budget.max_tokens > 0).then_some(budget.max_tokens),
                ..SafetyGuardConfig::default()
            },
            Some(Arc::clone(&hitl)),
        ));
        let rt = TurnRuntime {
            profile,
            effective_default_role: "worker".to_owned(),
            base_ctx: ctx.clone(),
            enriching_session,
            role_executors: BTreeMap::new(),
            role_llms: BTreeMap::new(),
            merge_queue: None,
            mock_script: None,
            plan_mode_active: false,
            untrusted_repo: false,
            explicit_untrusted_repo: false,
            orchestrator: None,
            active_roster: None,
            llm_trace: LlmTraceSink::for_session_dir(ws, None),
            hitl,
            safety_guard: Some(safety_guard),
            interactive_limit_gate: true,
            turn_metadata: BTreeMap::new(),
            acp_force_new_session: false,
        };
        (rt, ctx)
    }

    #[test]
    fn desktop_hosted_profiles_unlimit_main_and_decouple_subagent_compaction() {
        let profiles_dir = resolve_profiles_dir(None);
        for scenario in [
            "cyber",
            "zero-day-audit",
            "code-audit",
            "commander",
            "deep-research",
            "software-dev",
        ] {
            let mut profile =
                load_effective_profile(&profiles_dir, None, Some(scenario), &[], None)
                    .unwrap_or_else(|e| panic!("load {scenario}: {e}"));
            profile.model.default_model = "glm-5.3".to_owned();
            constrain_hosted_profile_with_overrides(&mut profile, false, &BTreeMap::new());

            assert_eq!(profile.safety.budget.max_steps, 0, "{scenario} main max_steps");
            assert_eq!(profile.safety.budget.max_tokens, 0, "{scenario} main max_tokens");
            assert_eq!(
                profile.safety.budget.max_wall_secs, 0,
                "{scenario} main max_wall_secs"
            );
            assert_eq!(
                profile.plugins.config.m05_context_hygiene.compaction_max_tokens, None,
                "{scenario} parent compaction_max_tokens must be None"
            );
            assert_eq!(
                profile.plugins.config.m11_multi_agent_orchestrator.subagent_max_steps, 0,
                "{scenario} Desktop subagent_max_steps must default to unlimited"
            );
            assert_eq!(
                profile.plugins.config.m11_multi_agent_orchestrator.subagent_timeout_secs, 0,
                "{scenario} Desktop subagent_timeout_secs must default to unlimited"
            );
            assert_eq!(
                profile.plugins.config.m11_multi_agent_orchestrator.sticky_resume_enabled,
                Some(true),
                "{scenario} Desktop must enable sticky_resume_enabled"
            );

            let parent_cfg =
                crate::policy::telemetry::effective_engine_config_for_profile(&profile, None);
            let subagent_cfg =
                crate::policy::telemetry::effective_subagent_engine_config_for_profile(
                    &profile, None,
                );
            // GLM-5.3 defaults to 1,024,000 window -> 50% parent threshold = 512,000.
            assert_eq!(
                parent_cfg.compaction_token_threshold,
                Some(512_000),
                "{scenario} parent GLM-5.3 compaction threshold"
            );
            if scenario == "software-dev" {
                assert_eq!(
                    profile
                        .plugins
                        .config
                        .m11_multi_agent_orchestrator
                        .subagent_compaction_max_tokens,
                    None
                );
                assert_eq!(subagent_cfg.compaction_token_threshold, Some(512_000));
            } else {
                assert_eq!(
                    profile
                        .plugins
                        .config
                        .m11_multi_agent_orchestrator
                        .subagent_compaction_max_tokens,
                    Some(128_000),
                    "{scenario} subagent_compaction_max_tokens"
                );
                assert_eq!(
                    subagent_cfg.compaction_token_threshold,
                    Some(128_000),
                    "{scenario} subagent GLM-5.3 compaction threshold must be capped at 128k"
                );
            }
        }
    }

    #[tokio::test]
    async fn limit_gate_extends_budget_and_continues_in_place_on_approval() {
        let ws = TempWs::new("extend");
        let hitl = Arc::new(ScriptedAskHitl::new(vec![AskUserResponse {
            answered: true,
            answer: "1) Extend limit and continue".to_owned(),
        }]));
        let initial_budget = BudgetLimits {
            max_steps: 2,
            max_tokens: 50_000,
            max_wall_secs: 0,
        };
        let (rt, ctx) = make_runtime(ws.path(), hitl.clone(), initial_budget);
        let exec = Arc::new(ScriptedExecutor::new(vec![
            Ok(AgentRunOutcome {
                task_id: TaskId::new(),
                agent_id: AgentId::from_string("worker"),
                executor_kind: ExecutorKind::Native,
                final_output: String::new(),
                steps: 2,
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 50,
                    ..Default::default()
                },
                head_event_id: None,
                verified: false,
                termination: RunTermination::BudgetExceeded {
                    reason: "max_steps (2) exceeded".to_owned(),
                },
            }),
            Ok(AgentRunOutcome {
                task_id: TaskId::new(),
                agent_id: AgentId::from_string("worker"),
                executor_kind: ExecutorKind::Native,
                final_output: "Completed after budget extension.".to_owned(),
                steps: 1,
                usage: TokenUsage {
                    input_tokens: 80,
                    output_tokens: 40,
                    ..Default::default()
                },
                head_event_id: None,
                verified: true,
                termination: RunTermination::Completed,
            }),
        ]));
        let exec_dyn: Arc<dyn AgentExecutor> = exec.clone();
        let task = build_turn_task(&rt, "worker", "Solve task".to_owned(), false, false, &[]);
        let outcome = run_native_turn_with_limit_gate(&rt, &exec_dyn, "worker", task, &ctx)
            .await
            .expect("extended turn should succeed");
        assert!(outcome.verified);
        assert_eq!(outcome.final_output, "Completed after budget extension.");
        assert_eq!(outcome.steps, 3);
        assert_eq!(outcome.usage.total_tokens(), 270);
        assert_eq!(hitl.questions.lock().unwrap().len(), 1);
        let budgets = exec.seen_budgets.lock().unwrap().clone();
        assert_eq!(budgets.len(), 2);
        assert_eq!(budgets[0].max_steps, 2);
        assert_eq!(budgets[1].max_steps, 52);
        assert_eq!(ctx.session.budget_limits().await.max_steps, 52);
    }

    #[tokio::test]
    async fn limit_gate_handles_max_stop_retries_bypass_option() {
        let ws = TempWs::new("extend");
        let hitl = Arc::new(ScriptedAskHitl::new(vec![AskUserResponse {
            answered: true,
            answer: "2) Accept current output and bypass stop verification".to_owned(),
        }]));
        let (rt, ctx) = make_runtime(
            ws.path(),
            hitl.clone(),
            BudgetLimits {
                max_steps: 0,
                max_tokens: 0,
                max_wall_secs: 0,
            },
        );
        let exec: Arc<dyn AgentExecutor> = Arc::new(ScriptedExecutor::new(vec![Ok(
            AgentRunOutcome {
                task_id: TaskId::new(),
                agent_id: AgentId::from_string("worker"),
                executor_kind: ExecutorKind::Native,
                final_output: "Here is the verified summary.".to_owned(),
                steps: 3,
                usage: TokenUsage::default(),
                head_event_id: None,
                verified: false,
                termination: RunTermination::MaxStopRetriesExceeded {
                    retries: 2,
                    last_feedback: "lint warning".to_owned(),
                },
            },
        )]));
        let task = build_turn_task(&rt, "worker", "Summarize".to_owned(), false, false, &[]);
        let outcome = run_native_turn_with_limit_gate(&rt, &exec, "worker", task, &ctx)
            .await
            .expect("bypassed stop verification should finish cleanly");
        assert!(outcome.verified);
        assert!(matches!(outcome.termination, RunTermination::Completed));
        assert_eq!(outcome.final_output, "Here is the verified summary.");
        assert_eq!(hitl.questions.lock().unwrap().len(), 1);
    }
}
