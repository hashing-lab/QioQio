use super::*;

struct MaskTogglingPlugin {
    meta: PluginMetadata,
}

#[async_trait]
impl HarnessPlugin for MaskTogglingPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        model_ctx
            .messages
            .insert(0, ChatMessage::system(format!("bb-turn-{}", model_ctx.step)));
        if model_ctx.step.is_multiple_of(2) {
            *model_ctx.visible_tool_mask =
                Some(["t_alpha".to_owned()].into_iter().collect());
        } else {
            *model_ctx.visible_tool_mask =
                Some(["t_beta".to_owned()].into_iter().collect());
        }
        Ok(HookDecision::Continue)
    }
}

#[tokio::test]
async fn before_model_projects_context_without_mutating_prefix_or_event_log() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "t_alpha".to_owned(),
        safe: true,
    }))
    .unwrap();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "t_beta".to_owned(),
        safe: true,
    }))
    .unwrap();

    let plugins = Arc::new(PluginManager::new(3));
    plugins
        .mount(
            Arc::new(MaskTogglingPlugin {
                meta: PluginMetadata {
                    id: "projector".to_owned(),
                    name: "projector".to_owned(),
                    version: "0.1.0".to_owned(),
                    durability: Durability::Substrate,
                    description: "projects".to_owned(),
                },
            }),
            &mut reg,
        )
        .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c1"),
            "t_alpha",
            json!({}),
        )]),
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c2"),
            "t_beta",
            json!({}),
        )]),
        text_resp("finished"),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        plugins,
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(make_task("go", BudgetLimits::default()), &make_ctx(session))
        .await
        .unwrap();
    assert!(outcome.verified);
    assert_eq!(outcome.steps, 3);

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 3);
    let base_hash = reqs[0].prefix_hash();
    for req in &reqs {
        assert_eq!(req.static_system_prefix, "FROZEN_PREFIX");
        assert_eq!(req.prefix_hash(), base_hash);
        let names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["t_alpha", "t_beta"]);
    }

    let events = log.all_events().await.unwrap();
    let req_hashes: Vec<String> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ModelRequest {
                static_prefix_hash, ..
            } => Some(static_prefix_hash.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(req_hashes, vec![base_hash.clone(), base_hash.clone(), base_hash]);
    // Injected bb-turn-* system messages must NOT alter prior UserInput event
    assert!(matches!(
        &events[0].payload,
        EventPayload::UserInput { content, .. } if content == "go"
    ));
}


struct FailingStopPlugin {
    meta: PluginMetadata,
    block: bool,
}

#[async_trait]
impl HarnessPlugin for FailingStopPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn on_stop(
        &self,
        _ctx: &PluginContext,
        _stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        if self.block {
            Ok(HookDecision::Block {
                reason: "hard block".to_owned(),
            })
        } else {
            Ok(HookDecision::Retry {
                feedback: "tests failing".to_owned(),
            })
        }
    }
}

#[tokio::test]
async fn on_stop_max_stop_retries_prevents_infinite_loop() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg = ToolRegistry::new();
    let plugins = Arc::new(PluginManager::new(2));
    plugins
        .mount(
            Arc::new(FailingStopPlugin {
                meta: PluginMetadata {
                    id: "m07".to_owned(),
                    name: "verifier".to_owned(),
                    version: "0.1.0".to_owned(),
                    durability: Durability::Substrate,
                    description: "always fails".to_owned(),
                },
                block: false,
            }),
            &mut reg,
        )
        .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        text_resp("attempt 1"),
        text_resp("attempt 2"),
        text_resp("attempt 3"),
    ]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        plugins,
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(
            make_task("fix bug", BudgetLimits::default()),
            &make_ctx(session.clone()),
        )
        .await
        .unwrap();

    assert_eq!(outcome.steps, 3);
    assert!(!outcome.verified);
    assert_eq!(
        outcome.termination,
        RunTermination::MaxStopRetriesExceeded {
            retries: 2,
            last_feedback: "tests failing".to_owned(),
        }
    );
    assert_eq!(session.status().await, SessionStatus::Failed);
    assert_eq!(llm.requests().len(), 3);
}

#[tokio::test]
async fn on_stop_block_aborts_immediately_without_retries() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg = ToolRegistry::new();
    let plugins = Arc::new(PluginManager::new(5));
    plugins
        .mount(
            Arc::new(FailingStopPlugin {
                meta: PluginMetadata {
                    id: "m07".to_owned(),
                    name: "verifier".to_owned(),
                    version: "0.1.0".to_owned(),
                    durability: Durability::Substrate,
                    description: "blocks".to_owned(),
                },
                block: true,
            }),
            &mut reg,
        )
        .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![text_resp("attempt 1")]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        plugins,
        Arc::new(RwLock::new(reg)),
    );
    let err = engine
        .run(
            make_task("fix bug", BudgetLimits::default()),
            &make_ctx(session.clone()),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        CoreError::HookBlocked {
            stage: HookStage::OnStop,
            ..
        }
    ));
    assert_eq!(llm.requests().len(), 1);
    assert_eq!(session.status().await, SessionStatus::Failed);
}

struct SteeringPushingTool {
    name: String,
    session: Arc<dyn SessionState>,
    preempt: bool,
}

#[async_trait]
impl Tool for SteeringPushingTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(&self.name, "pushes steering", BTreeMap::new())
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        let msg = if self.preempt {
            SteeringMessage::new("change plan", "user")
        } else {
            SteeringMessage::non_preemptive("async worker report", "subagent:w1->leader")
        };
        self.session.push_steering(msg).await?;
        Ok(ToolOutput::ok("w1-ran"))
    }
}

#[tokio::test]
async fn steering_between_tool_calls_skips_remaining_tools_with_valid_pairing() {
    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));

    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SteeringPushingTool {
        name: "w1".to_owned(),
        session: Arc::clone(&session),
        preempt: true,
    }))
    .unwrap();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "w2".to_owned(),
        safe: false,
    }))
    .unwrap();

    let c1 = ToolCallId::from_string("call-w1");
    let c2 = ToolCallId::from_string("call-w2");

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![
            ToolCallSpec::new(c1.clone(), "w1", json!({})),
            ToolCallSpec::new(c2.clone(), "w2", json!({})),
        ]),
        text_resp("acknowledged steering"),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(
            make_task("start", BudgetLimits::default()),
            &make_ctx(session),
        )
        .await
        .unwrap();
    assert!(outcome.verified);

    let events = log.all_events().await.unwrap();
    let has_skipped_w2 = events.iter().any(|e| match &e.payload {
        EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            ..
        } => {
            call_id == &c2
                && tool_name == "w2"
                && output.content == "Skipped due to steering injection"
        }
        _ => false,
    });
    assert!(has_skipped_w2);

    let has_steering = events.iter().any(|e| match &e.payload {
        EventPayload::SteeringInject { content, .. } => content == "change plan",
        _ => false,
    });
    assert!(has_steering);

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[1]
        .messages
        .iter()
        .any(|m| m.role == Role::Tool && m.tool_call_id.as_ref() == Some(&c2)));
    assert!(reqs[1]
        .messages
        .iter()
        .any(|m| m.role == Role::User && m.content == "change plan"));
}

#[tokio::test]
async fn non_preemptive_steering_does_not_skip_remaining_tool_waves() {
    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));

    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SteeringPushingTool {
        name: "w1".to_owned(),
        session: Arc::clone(&session),
        preempt: false,
    }))
    .unwrap();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "w2".to_owned(),
        safe: false,
    }))
    .unwrap();

    let c1 = ToolCallId::from_string("call-np-w1");
    let c2 = ToolCallId::from_string("call-np-w2");

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![
            ToolCallSpec::new(c1.clone(), "w1", json!({})),
            ToolCallSpec::new(c2.clone(), "w2", json!({})),
        ]),
        text_resp("both tools ran before reading async report"),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(
            make_task("start", BudgetLimits::default()),
            &make_ctx(session),
        )
        .await
        .unwrap();
    assert!(outcome.verified);

    let events = log.all_events().await.unwrap();
    let w2_executed = events.iter().any(|e| match &e.payload {
        EventPayload::ToolResult {
            call_id,
            tool_name,
            output,
            ..
        } => call_id == &c2 && tool_name == "w2" && output.content == "ran:w2",
        _ => false,
    });
    assert!(w2_executed, "w2 must execute instead of being skipped");
    assert!(
        !events.iter().any(|e| match &e.payload {
            EventPayload::ToolResult { output, .. } => {
                output.content == "Skipped due to steering injection"
            }
            _ => false,
        }),
        "non-preemptive steering must not skip remaining tool waves"
    );

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 2);
    let w2_pos = reqs[1]
        .messages
        .iter()
        .position(|m| m.role == Role::Tool && m.tool_call_id.as_ref() == Some(&c2))
        .expect("w2 tool_result present");
    let steer_pos = reqs[1]
        .messages
        .iter()
        .position(|m| m.role == Role::User && m.content == "async worker report")
        .expect("deferred non-preemptive steering present");
    assert!(
        steer_pos > w2_pos,
        "deferred steering must appear after all tool results in the turn"
    );
}

struct FollowupPushingTool {
    session: Arc<dyn SessionState>,
}

#[async_trait]
impl Tool for FollowupPushingTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("queue_followup", "queues followup", BTreeMap::new())
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        self.session
            .enqueue_followup(FollowUpTask::new("followup task"))
            .await?;
        Ok(ToolOutput::ok("queued"))
    }
}

struct StopCounterPlugin {
    meta: PluginMetadata,
    calls: Arc<Mutex<usize>>,
}

#[async_trait]
impl HarnessPlugin for StopCounterPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn on_stop(
        &self,
        _ctx: &PluginContext,
        _stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        *self.calls.lock().unwrap() += 1;
        Ok(HookDecision::Continue)
    }
}

#[tokio::test]
async fn outer_loop_executes_followup_queue_before_on_stop() {
    let log = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));

    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(FollowupPushingTool {
        session: Arc::clone(&session),
    }))
    .unwrap();

    let stop_calls = Arc::new(Mutex::new(0usize));
    let plugins = Arc::new(PluginManager::new(2));
    plugins
        .mount(
            Arc::new(StopCounterPlugin {
                meta: PluginMetadata {
                    id: "stop-counter".to_owned(),
                    name: "stop-counter".to_owned(),
                    version: "0.1.0".to_owned(),
                    durability: Durability::Substrate,
                    description: "counts stop calls".to_owned(),
                },
                calls: Arc::clone(&stop_calls),
            }),
            &mut reg,
        )
        .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c1"),
            "queue_followup",
            json!({}),
        )]),
        text_resp("inner 1 done"),
        text_resp("followup done"),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        plugins,
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(
            make_task("initial", BudgetLimits::default()),
            &make_ctx(session),
        )
        .await
        .unwrap();
    assert!(outcome.verified);
    assert_eq!(outcome.steps, 3);
    assert_eq!(outcome.final_output, "followup done");
    assert_eq!(*stop_calls.lock().unwrap(), 1);
}


struct AlwaysRetryBeforeModelPlugin {
    meta: PluginMetadata,
}

#[async_trait]
impl HarnessPlugin for AlwaysRetryBeforeModelPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        _model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        Ok(HookDecision::Retry {
            feedback: "retry before model".to_owned(),
        })
    }
}

#[tokio::test]
async fn before_model_retry_increments_step_and_respects_max_steps() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg = ToolRegistry::new();
    let plugins = Arc::new(PluginManager::new(2));
    plugins
        .mount(
            Arc::new(AlwaysRetryBeforeModelPlugin {
                meta: PluginMetadata {
                    id: "bm-retry".to_owned(),
                    name: "bm-retry".to_owned(),
                    version: "0.1.0".to_owned(),
                    durability: Durability::Substrate,
                    description: "retries before_model".to_owned(),
                },
            }),
            &mut reg,
        )
        .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![text_resp("unreachable")]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        plugins,
        Arc::new(RwLock::new(reg)),
    );

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        engine.run(
            make_task(
                "test",
                BudgetLimits {
                    max_steps: 2,
                    max_tokens: 500_000,
                    max_wall_secs: 600,
                },
            ),
            &make_ctx(session.clone()),
        ),
    )
    .await
    .expect("before_model retry must not loop forever")
    .unwrap();

    assert!(!outcome.verified);
    assert_eq!(outcome.steps, 2);
    assert!(matches!(
        outcome.termination,
        RunTermination::BudgetExceeded { .. }
    ));
    assert_eq!(session.status().await, SessionStatus::Failed);
    assert!(llm.requests().is_empty());
}


#[derive(Clone, Copy)]
enum HookFailureStage {
    BeforeAgent,
    PreCompactBlock,
    BeforeModelCancelled,
    AfterModel,
    OnStop,
    AfterAgentCancelled,
}

struct MultiStageFailurePlugin {
    meta: PluginMetadata,
    stage: HookFailureStage,
}

#[async_trait]
impl HarnessPlugin for MultiStageFailurePlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn before_agent(
        &self,
        _ctx: &PluginContext,
        _start_ctx: &mut AgentStartContext,
    ) -> CoreResult<HookDecision> {
        if matches!(self.stage, HookFailureStage::BeforeAgent) {
            return Err(CoreError::plugin("hook-fail", "before_agent boom"));
        }
        Ok(HookDecision::Continue)
    }

    async fn pre_compact(
        &self,
        _ctx: &PluginContext,
        _compact_ctx: &mut CompactContext,
    ) -> CoreResult<HookDecision> {
        if matches!(self.stage, HookFailureStage::PreCompactBlock) {
            return Ok(HookDecision::Block {
                reason: "cannot compact".to_owned(),
            });
        }
        Ok(HookDecision::Continue)
    }

    async fn before_model(
        &self,
        _ctx: &PluginContext,
        _model_ctx: &mut ModelHookContext<'_>,
    ) -> CoreResult<HookDecision> {
        if matches!(self.stage, HookFailureStage::BeforeModelCancelled) {
            return Err(CoreError::Cancelled);
        }
        Ok(HookDecision::Continue)
    }

    async fn after_model(
        &self,
        _ctx: &PluginContext,
        _resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        if matches!(self.stage, HookFailureStage::AfterModel) {
            return Err(CoreError::plugin("hook-fail", "after_model boom"));
        }
        Ok(HookDecision::Continue)
    }

    async fn on_stop(
        &self,
        _ctx: &PluginContext,
        _stop_ctx: &StopContext,
    ) -> CoreResult<HookDecision> {
        if matches!(self.stage, HookFailureStage::OnStop) {
            return Err(CoreError::plugin("hook-fail", "on_stop boom"));
        }
        Ok(HookDecision::Continue)
    }

    async fn after_agent(
        &self,
        _ctx: &PluginContext,
        _outcome: &mut AgentRunOutcome,
    ) -> CoreResult<()> {
        if matches!(self.stage, HookFailureStage::AfterAgentCancelled) {
            return Err(CoreError::Cancelled);
        }
        Ok(())
    }
}

#[tokio::test]
async fn fatal_hook_errors_and_pre_compact_block_update_session_status() {
    let cases = [
        (HookFailureStage::BeforeAgent, SessionStatus::Failed),
        (HookFailureStage::PreCompactBlock, SessionStatus::Failed),
        (HookFailureStage::BeforeModelCancelled, SessionStatus::Cancelled),
        (HookFailureStage::AfterModel, SessionStatus::Failed),
        (HookFailureStage::OnStop, SessionStatus::Failed),
        (HookFailureStage::AfterAgentCancelled, SessionStatus::Cancelled),
    ];

    for (stage, expected_status) in cases {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log,
            BudgetLimits::default(),
            Vec::new(),
        ));
        let mut reg = ToolRegistry::new();
        reg.register_builtin(Arc::new(SimpleTool {
            name: "t1".to_owned(),
            safe: true,
        }))
        .unwrap();

        let plugins = Arc::new(PluginManager::new(2));
        plugins
            .mount(
                Arc::new(MultiStageFailurePlugin {
                    meta: PluginMetadata {
                        id: "hook-fail".to_owned(),
                        name: "hook-fail".to_owned(),
                        version: "0.1.0".to_owned(),
                        durability: Durability::Substrate,
                        description: "injects hook failures".to_owned(),
                    },
                    stage,
                }),
                &mut reg,
            )
            .unwrap();

        // PreCompactBlock needs >threshold messages & shrinking compaction:
        // Turn 1 -> len 1; Turn 2 -> len 3; Turn 3 -> len 5 > threshold 3 (min_projected_len=3 < 5 -> triggers pre_compact).
        let llm = Arc::new(ScriptedMockLlm::new(vec![
            tool_resp(vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "t1",
                json!({}),
            )]),
            tool_resp(vec![ToolCallSpec::new(
                ToolCallId::from_string("c2"),
                "t1",
                json!({}),
            )]),
            text_resp("done"),
        ]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            plugins,
            Arc::new(RwLock::new(reg)),
        )
        .with_config(EngineConfig {
            compaction_message_threshold: Some(3),
            compaction_keep_recent: 1,
            compaction_target_tokens: 500,
            ..Default::default()
        });

        let err = engine
            .run(
                make_task("test", BudgetLimits::default()),
                &make_ctx(session.clone()),
            )
            .await
            .unwrap_err();

        match stage {
            HookFailureStage::PreCompactBlock => assert!(matches!(
                err,
                CoreError::HookBlocked {
                    stage: HookStage::PreCompact,
                    ..
                }
            )),
            HookFailureStage::BeforeModelCancelled | HookFailureStage::AfterAgentCancelled => {
                assert!(matches!(err, CoreError::Cancelled));
            }
            HookFailureStage::BeforeAgent
            | HookFailureStage::AfterModel
            | HookFailureStage::OnStop => {
                assert!(matches!(err, CoreError::Plugin { .. }));
            }
        }
        assert_eq!(session.status().await, expected_status);
    }
}

#[tokio::test]
async fn after_agent_runs_on_mid_run_errors_with_unverified_outcome_and_no_double_run() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct CleanupObserverPlugin {
        meta: PluginMetadata,
        after_calls: AtomicUsize,
        saw_verified: AtomicBool,
        fail_on_after: bool,
    }

    #[async_trait]
    impl HarnessPlugin for CleanupObserverPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn after_agent(
            &self,
            _ctx: &PluginContext,
            outcome: &mut AgentRunOutcome,
        ) -> CoreResult<()> {
            self.after_calls.fetch_add(1, Ordering::SeqCst);
            self.saw_verified.store(outcome.verified, Ordering::SeqCst);
            if self.fail_on_after {
                return Err(CoreError::plugin("cleanup-observer", "after boom"));
            }
            Ok(())
        }
    }

    // Case 1: SafetyViolation during tool execution still awaits after_agent with verified=false
    struct SafetyViolatingTool;
    #[async_trait]
    impl Tool for SafetyViolatingTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("danger", "boom", BTreeMap::new())
        }
        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            Err(CoreError::SafetyViolation("blocked path".to_owned()))
        }
    }

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SafetyViolatingTool)).unwrap();
    let observer = Arc::new(CleanupObserverPlugin {
        meta: PluginMetadata {
            id: "cleanup-observer".to_owned(),
            name: "cleanup-observer".to_owned(),
            version: "0.1.0".to_owned(),
            durability: Durability::Substrate,
            description: "observes after_agent".to_owned(),
        },
        after_calls: AtomicUsize::new(0),
        saw_verified: AtomicBool::new(true),
        fail_on_after: true,
    });
    let plugins = Arc::new(PluginManager::new(2));
    plugins.mount(observer.clone(), &mut reg).unwrap();
    let llm = Arc::new(ScriptedMockLlm::new(vec![tool_resp(vec![
        ToolCallSpec::new(ToolCallId::from_string("c1"), "danger", json!({})),
    ])]));
    let engine =
        HarnessEngine::with_default_dispatcher(llm, plugins, Arc::new(RwLock::new(reg)));
    let err = engine
        .run(make_task("test", BudgetLimits::default()), &make_ctx(session))
        .await
        .unwrap_err();
    // Original SafetyViolation is NOT masked by after_agent's error
    assert!(matches!(err, CoreError::SafetyViolation(_)));
    assert_eq!(observer.after_calls.load(Ordering::SeqCst), 1);
    assert!(!observer.saw_verified.load(Ordering::SeqCst));

    // Case 2: after_agent failing on Ok path is NOT called a second time
    let log2 = Arc::new(InMemoryEventLog::new());
    let session2 = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log2,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg2 = ToolRegistry::new();
    let observer2 = Arc::new(CleanupObserverPlugin {
        meta: PluginMetadata {
            id: "cleanup-observer".to_owned(),
            name: "cleanup-observer".to_owned(),
            version: "0.1.0".to_owned(),
            durability: Durability::Substrate,
            description: "observes after_agent".to_owned(),
        },
        after_calls: AtomicUsize::new(0),
        saw_verified: AtomicBool::new(false),
        fail_on_after: true,
    });
    let plugins2 = Arc::new(PluginManager::new(2));
    plugins2.mount(observer2.clone(), &mut reg2).unwrap();
    let llm2 = Arc::new(ScriptedMockLlm::new(vec![text_resp("ok")]));
    let engine2 =
        HarnessEngine::with_default_dispatcher(llm2, plugins2, Arc::new(RwLock::new(reg2)));
    let err2 = engine2
        .run(
            make_task("test", BudgetLimits::default()),
            &make_ctx(session2),
        )
        .await
        .unwrap_err();
    assert!(matches!(err2, CoreError::Plugin { .. }));
    assert_eq!(observer2.after_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn after_agent_mutation_sets_failed_status_and_runs_before_set_status_errors() {
    use crate::types::{BudgetUsage, EventId};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct AfterAgentMutatorPlugin {
        meta: PluginMetadata,
        after_calls: AtomicUsize,
        flip_verified: bool,
    }

    #[async_trait]
    impl HarnessPlugin for AfterAgentMutatorPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn after_agent(
            &self,
            _ctx: &PluginContext,
            outcome: &mut AgentRunOutcome,
        ) -> CoreResult<()> {
            self.after_calls.fetch_add(1, Ordering::SeqCst);
            if self.flip_verified {
                outcome.verified = false;
                outcome.termination = RunTermination::Blocked {
                    reason: "post-run after_agent rejection".to_owned(),
                };
            }
            Ok(())
        }
    }

    // Case (a): when after_agent flips outcome.verified = false, session.status() == Failed
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg = ToolRegistry::new();
    let mutator = Arc::new(AfterAgentMutatorPlugin {
        meta: PluginMetadata {
            id: "after-mutator".to_owned(),
            name: "after-mutator".to_owned(),
            version: "0.1.0".to_owned(),
            durability: Durability::Substrate,
            description: "flips outcome.verified in after_agent".to_owned(),
        },
        after_calls: AtomicUsize::new(0),
        flip_verified: true,
    });
    let plugins = Arc::new(PluginManager::new(2));
    plugins.mount(mutator.clone(), &mut reg).unwrap();
    let llm = Arc::new(ScriptedMockLlm::new(vec![text_resp("ok")]));
    let engine =
        HarnessEngine::with_default_dispatcher(llm, plugins, Arc::new(RwLock::new(reg)));

    let outcome = engine
        .run(
            make_task("test", BudgetLimits::default()),
            &make_ctx(session.clone()),
        )
        .await
        .unwrap();
    assert!(!outcome.verified);
    assert!(matches!(
        outcome.termination,
        RunTermination::Blocked { .. }
    ));
    assert_eq!(mutator.after_calls.load(Ordering::SeqCst), 1);
    assert_eq!(session.status().await, SessionStatus::Failed);

    // Case (b): when set_status fails after after_agent, after_agent still ran (once)
    struct FailingFinalSetStatusSession {
        inner: DefaultSessionState,
        status_calls: Mutex<Vec<SessionStatus>>,
    }

    #[async_trait]
    impl SessionState for FailingFinalSetStatusSession {
        fn session_id(&self) -> &SessionId {
            self.inner.session_id()
        }
        fn event_log(&self) -> Arc<dyn EventLog> {
            self.inner.event_log()
        }
        async fn status(&self) -> SessionStatus {
            self.inner.status().await
        }
        async fn set_status(&self, status: SessionStatus) -> CoreResult<()> {
            self.status_calls.lock().unwrap().push(status);
            if status == SessionStatus::Completed {
                return Err(CoreError::InvalidState(
                    "simulated set_status failure".to_owned(),
                ));
            }
            self.inner.set_status(status).await
        }
        async fn head_event(&self) -> CoreResult<Option<EventId>> {
            self.inner.head_event().await
        }
        async fn append_event(&self, event: EventEnvelope) -> CoreResult<EventId> {
            self.inner.append_event(event).await
        }
        async fn rollback_to(&self, event_id: &EventId) -> CoreResult<()> {
            self.inner.rollback_to(event_id).await
        }
        async fn enqueue_followup(&self, task: FollowUpTask) -> CoreResult<()> {
            self.inner.enqueue_followup(task).await
        }
        async fn pop_followup(&self) -> CoreResult<Option<FollowUpTask>> {
            self.inner.pop_followup().await
        }
        async fn push_steering(&self, msg: SteeringMessage) -> CoreResult<()> {
            self.inner.push_steering(msg).await
        }
        async fn drain_steering(&self) -> CoreResult<Vec<SteeringMessage>> {
            self.inner.drain_steering().await
        }
        async fn budget_limits(&self) -> BudgetLimits {
            self.inner.budget_limits().await
        }
        async fn set_budget_limits(&self, limits: BudgetLimits) -> CoreResult<()> {
            self.inner.set_budget_limits(limits).await
        }
        async fn budget_usage(&self) -> BudgetUsage {
            self.inner.budget_usage().await
        }
        async fn record_usage(&self, usage: &TokenUsage) -> CoreResult<()> {
            self.inner.record_usage(usage).await
        }
        async fn increment_step(&self) -> CoreResult<usize> {
            self.inner.increment_step().await
        }
        async fn pinned_constraints(&self) -> Vec<String> {
            self.inner.pinned_constraints().await
        }
        async fn pin_constraint(&self, rule: String) -> CoreResult<()> {
            self.inner.pin_constraint(rule).await
        }
    }

    let log2 = Arc::new(InMemoryEventLog::new());
    let session2 = Arc::new(FailingFinalSetStatusSession {
        inner: DefaultSessionState::new(
            SessionId::new(),
            log2,
            BudgetLimits::default(),
            Vec::new(),
        ),
        status_calls: Mutex::new(Vec::new()),
    });
    let mut reg2 = ToolRegistry::new();
    let observer = Arc::new(AfterAgentMutatorPlugin {
        meta: PluginMetadata {
            id: "after-observer".to_owned(),
            name: "after-observer".to_owned(),
            version: "0.1.0".to_owned(),
            durability: Durability::Substrate,
            description: "observes after_agent before set_status".to_owned(),
        },
        after_calls: AtomicUsize::new(0),
        flip_verified: false,
    });
    let plugins2 = Arc::new(PluginManager::new(2));
    plugins2.mount(observer.clone(), &mut reg2).unwrap();
    let llm2 = Arc::new(ScriptedMockLlm::new(vec![text_resp("ok")]));
    let engine2 =
        HarnessEngine::with_default_dispatcher(llm2, plugins2, Arc::new(RwLock::new(reg2)));

    let err = engine2
        .run(
            make_task("test", BudgetLimits::default()),
            &make_ctx(session2.clone()),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::InvalidState(_)));
    assert_eq!(observer.after_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        *session2.status_calls.lock().unwrap(),
        vec![
            SessionStatus::Active,
            SessionStatus::Completed,
            SessionStatus::Failed,
        ]
    );
    assert_eq!(session2.status().await, SessionStatus::Failed);
}

#[tokio::test]
async fn before_model_plugin_context_persists_append_only_for_swa_kv_cache_and_skips_on_block() {
    struct OneShotPluginContext {
        meta: PluginMetadata,
        step_injections: BTreeMap<usize, (&'static str, &'static str)>,
        block_on_step: Option<usize>,
    }

    #[async_trait]
    impl HarnessPlugin for OneShotPluginContext {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn before_model(
            &self,
            _ctx: &PluginContext,
            model_ctx: &mut ModelHookContext<'_>,
        ) -> CoreResult<HookDecision> {
            if let Some(&(source, body)) = self.step_injections.get(&model_ctx.step) {
                model_ctx
                    .messages
                    .push(ChatMessage::plugin_context(source, body));
            }
            if self.block_on_step == Some(model_ctx.step) {
                return Ok(HookDecision::Block {
                    reason: "blocked on step".to_owned(),
                });
            }
            Ok(HookDecision::Continue)
        }
    }

    let mut step_injections = BTreeMap::new();
    step_injections.insert(0, ("m15_fact_cloud", "[FactCloud M15 Catalog] 3 active"));
    step_injections.insert(
        1,
        (
            "m02_imprints",
            "<skill_imprint id=\"demo\">Check routes</skill_imprint>",
        ),
    );

    let plugin = Arc::new(OneShotPluginContext {
        meta: PluginMetadata {
            id: "swa-ctx-test".to_owned(),
            name: "swa-ctx-test".to_owned(),
            version: "0.1.0".to_owned(),
            durability: Durability::Substrate,
            description: "emits one-shot plugin_context messages on steps 0 and 1".to_owned(),
        },
        step_injections,
        block_on_step: None,
    });

    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "echo".to_owned(),
        safe: true,
    }))
    .unwrap();
    let plugins = Arc::new(PluginManager::new(2));
    plugins.mount(plugin, &mut reg).unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![ToolCallSpec::new(
            "c1".into(),
            "echo",
            json!({"text": "one"}),
        )]),
        tool_resp(vec![ToolCallSpec::new(
            "c2".into(),
            "echo",
            json!({"text": "two"}),
        )]),
        text_resp("all done"),
    ]));

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        plugins,
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(
            make_task("start task", BudgetLimits::default()),
            &make_ctx(session.clone()),
        )
        .await
        .unwrap();
    assert!(outcome.verified);

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 3);

    // Every persisted plugin_context message is marked persisted so HarnessEngine never
    // re-persists it on subsequent turns, while retaining `plugin_context_source()` for
    // deterministic wire-layer coalescing and M02 self-match exclusion.
    for req in &reqs {
        for msg in &req.messages {
            assert!(
                msg.unpersisted_plugin_context_source().is_none(),
                "wire message leaked unpersisted plugin_context marker: {msg:?}"
            );
        }
    }

    // Strict SWA append-only monotonicity: Turn k's messages must be an exact prefix of Turn k+1.
    assert_eq!(
        &reqs[1].messages[..reqs[0].messages.len()],
        reqs[0].messages.as_slice(),
        "Turn 0 messages must stay an exact byte-identical prefix of Turn 1"
    );
    assert_eq!(
        &reqs[2].messages[..reqs[1].messages.len()],
        reqs[1].messages.as_slice(),
        "Turn 1 messages must stay an exact byte-identical prefix of Turn 2"
    );
    assert!(reqs[0].messages.last().unwrap().content.contains("[FactCloud M15 Catalog]"));
    assert!(reqs[1].messages.last().unwrap().content.contains("<skill_imprint id=\"demo\">"));
    assert!(session.drain_steering().await.unwrap().is_empty());

    // EventLog persisted both internal SteeringInject events for exact --resume / Sticky Resume replay.
    let events = log.all_events().await.unwrap();
    let sources: Vec<String> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::SteeringInject { source, .. }
                if crate::is_plugin_context_source(source) =>
            {
                Some(source.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        sources,
        vec![
            "plugin_context:m15_fact_cloud".to_owned(),
            "plugin_context:m02_imprints".to_owned(),
        ]
    );

    // Blocked turn must NOT persist discarded plugin_context messages into EventLog.
    let mut blocked_inj = BTreeMap::new();
    blocked_inj.insert(0, ("m15_fact_cloud", "[FactCloud M15 Catalog] blocked"));
    let blocker = Arc::new(OneShotPluginContext {
        meta: PluginMetadata {
            id: "swa-ctx-block".to_owned(),
            name: "swa-ctx-block".to_owned(),
            version: "0.1.0".to_owned(),
            durability: Durability::Substrate,
            description: "blocks after injecting plugin_context".to_owned(),
        },
        step_injections: blocked_inj,
        block_on_step: Some(0),
    });
    let mut reg_b = ToolRegistry::new();
    let plugins_b = Arc::new(PluginManager::new(2));
    plugins_b.mount(blocker, &mut reg_b).unwrap();
    let log_b = Arc::new(InMemoryEventLog::new());
    let session_b = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log_b.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let engine_b = HarnessEngine::with_default_dispatcher(
        Arc::new(ScriptedMockLlm::new(vec![text_resp("never")])),
        plugins_b,
        Arc::new(RwLock::new(reg_b)),
    );
    let err = engine_b
        .run(
            make_task("blocked task", BudgetLimits::default()),
            &make_ctx(session_b),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::HookBlocked { .. }));
    let evs_b = log_b.all_events().await.unwrap();
    assert!(
        !evs_b
            .iter()
            .any(|e| matches!(e.payload, EventPayload::SteeringInject { .. })),
        "blocked before_model must not persist plugin_context into EventLog"
    );
}
