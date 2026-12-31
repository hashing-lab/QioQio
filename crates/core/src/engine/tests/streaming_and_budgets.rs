use super::*;

#[tokio::test]
async fn budget_limits_halt_runaway_tool_loop() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));

    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "spin".to_owned(),
        safe: true,
    }))
    .unwrap();

    let loop_call = ToolCallSpec::new(ToolCallId::from_string("c"), "spin", json!({}));
    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![loop_call.clone()]),
        tool_resp(vec![loop_call.clone()]),
        tool_resp(vec![loop_call]),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(
            make_task(
                "loop",
                BudgetLimits {
                    max_steps: 2,
                    max_tokens: 500_000,
                    max_wall_secs: 600,
                },
            ),
            &make_ctx(session),
        )
        .await
        .unwrap();

    assert!(!outcome.verified);
    assert_eq!(outcome.steps, 2);
    assert!(matches!(
        outcome.termination,
        RunTermination::BudgetExceeded { .. }
    ));
}


struct ErrorInjectorPlugin {
    meta: PluginMetadata,
    model_err: Option<fn() -> CoreError>,
    tool_err: Option<fn() -> CoreError>,
}

#[async_trait]
impl HarnessPlugin for ErrorInjectorPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn wrap_model_call<'a>(
        &self,
        _ctx: &PluginContext,
        req: LlmRequest,
        next: ModelCallNext<'a>,
    ) -> CoreResult<LlmResponse> {
        if let Some(make_err) = self.model_err {
            return Err(make_err());
        }
        next.call(req).await
    }

    async fn wrap_tool_call<'a>(
        &self,
        _ctx: &PluginContext,
        _tool_ctx: &ToolContext,
        call: ToolCallSpec,
        next: ToolCallNext<'a>,
    ) -> CoreResult<ToolOutput> {
        if let Some(make_err) = self.tool_err {
            return Err(make_err());
        }
        next.call(call).await
    }
}

#[tokio::test]
async fn run_updates_session_status_on_fatal_model_and_tool_errors() {
    struct FatalCase {
        on_model: bool,
        make_err: fn() -> CoreError,
        expected_status: SessionStatus,
    }

    let cases = [
        FatalCase {
            on_model: true,
            make_err: || CoreError::SafetyViolation("blocked model".to_owned()),
            expected_status: SessionStatus::Failed,
        },
        FatalCase {
            on_model: true,
            make_err: || CoreError::Cancelled,
            expected_status: SessionStatus::Cancelled,
        },
        FatalCase {
            on_model: false,
            make_err: || CoreError::SafetyViolation("blocked tool".to_owned()),
            expected_status: SessionStatus::Failed,
        },
        FatalCase {
            on_model: false,
            make_err: || CoreError::Cancelled,
            expected_status: SessionStatus::Cancelled,
        },
    ];

    for case in cases {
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
                Arc::new(ErrorInjectorPlugin {
                    meta: PluginMetadata {
                        id: "err-inj".to_owned(),
                        name: "err-inj".to_owned(),
                        version: "0.1.0".to_owned(),
                        durability: Durability::Substrate,
                        description: "injects fatal error".to_owned(),
                    },
                    model_err: case.on_model.then_some(case.make_err),
                    tool_err: (!case.on_model).then_some(case.make_err),
                }),
                &mut reg,
            )
            .unwrap();

        let llm = Arc::new(ScriptedMockLlm::new(vec![tool_resp(vec![
            ToolCallSpec::new(ToolCallId::from_string("c1"), "t1", json!({})),
        ])]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm,
            plugins,
            Arc::new(RwLock::new(reg)),
        );

        let err = engine
            .run(make_task("go", BudgetLimits::default()), &make_ctx(session.clone()))
            .await
            .unwrap_err();
        match case.expected_status {
            SessionStatus::Cancelled => assert!(matches!(err, CoreError::Cancelled)),
            SessionStatus::Failed => assert!(matches!(err, CoreError::SafetyViolation(_))),
            _ => unreachable!(),
        }
        assert_eq!(session.status().await, case.expected_status);
    }
}

#[tokio::test]
async fn budget_limits_max_tokens_terminates_cleanly() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "spin".to_owned(),
        safe: true,
    }))
    .unwrap();

    let loop_call = ToolCallSpec::new(ToolCallId::from_string("c"), "spin", json!({}));
    // Each tool_resp reports 10 input + 5 output = 15 tokens.
    // After 2 calls (30 tokens >= max_tokens 20), 3rd loop iteration terminates.
    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![loop_call.clone()]),
        tool_resp(vec![loop_call.clone()]),
        tool_resp(vec![loop_call]),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(
            make_task(
                "tokens",
                BudgetLimits {
                    max_steps: 10,
                    max_tokens: 20,
                    max_wall_secs: 600,
                },
            ),
            &make_ctx(session.clone()),
        )
        .await
        .unwrap();

    assert!(!outcome.verified);
    assert_eq!(outcome.steps, 2);
    assert_eq!(outcome.usage.total_tokens(), 30);
    assert!(matches!(
        outcome.termination,
        RunTermination::BudgetExceeded { ref reason } if reason.contains("max_tokens")
    ));
    assert_eq!(session.status().await, SessionStatus::Failed);
}


struct RejectFirstAfterModelPlugin {
    meta: PluginMetadata,
    attempts: Arc<Mutex<usize>>,
    feedback: String,
}

#[async_trait]
impl HarnessPlugin for RejectFirstAfterModelPlugin {
    fn metadata(&self) -> &PluginMetadata {
        &self.meta
    }

    async fn after_model(
        &self,
        _ctx: &PluginContext,
        _resp: &mut LlmResponse,
    ) -> CoreResult<HookDecision> {
        let mut count = self.attempts.lock().unwrap();
        *count += 1;
        if *count == 1 {
            Ok(HookDecision::Retry {
                feedback: self.feedback.clone(),
            })
        } else {
            Ok(HookDecision::Continue)
        }
    }
}

struct ChannelLlm {
    streams: Mutex<VecDeque<crate::LlmStream>>,
}

#[async_trait]
impl LlmProvider for ChannelLlm {
    fn provider_id(&self) -> &str {
        "channel"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        panic!("the engine must consume stream()")
    }

    async fn stream(&self, _request: LlmRequest) -> CoreResult<crate::LlmStream> {
        self.streams
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| CoreError::Model("test stream exhausted".to_owned()))
    }
}

#[tokio::test]
async fn native_stream_cancellation_and_missing_done_do_not_commit_or_execute() {
    let (cancelled_tx, cancelled_rx) = tokio::sync::mpsc::channel(1);
    let (broken_tx, broken_rx) = tokio::sync::mpsc::channel(1);
    let (success_tx, success_rx) = tokio::sync::mpsc::channel(2);
    let llm = Arc::new(ChannelLlm {
        streams: Mutex::new([cancelled_rx, broken_rx, success_rx].into()),
    });
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let executions = Arc::new(Mutex::new(0));
    let mut tools = ToolRegistry::new();
    tools.register_builtin(Arc::new(CountingTool {
        name: "count".to_owned(),
        executions: executions.clone(),
    })).unwrap();
    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        Arc::new(PluginManager::new(0)),
        Arc::new(RwLock::new(tools)),
    );
    let task = || make_task("run", BudgetLimits::default());
    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let mut ctx = make_ctx(session.clone());
    ctx.cancel_rx = Some(cancel_rx);

    cancelled_tx.send(Ok(LlmStreamChunk::TextDelta("partial".to_owned()))).await.unwrap();
    let cancel = async {
        // The single queue slot frees only after the engine receives the delta.
        let _slot = cancelled_tx.reserve().await.unwrap();
        cancel_tx.send(true).unwrap();
    };
    let (outcome, ()) = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        async { tokio::join!(engine.run(task(), &ctx), cancel) },
    ).await.unwrap();
    assert!(matches!(outcome, Err(CoreError::Cancelled)));
    assert!(cancelled_tx.is_closed());
    assert_eq!(session.status().await, SessionStatus::Cancelled);

    broken_tx.send(Ok(LlmStreamChunk::ToolCallDelta {
        index: 0,
        call_id: Some("incomplete".to_owned()),
        name: Some("count".to_owned()),
        arguments_delta: r#"{"p":"#.to_owned(),
    })).await.unwrap();
    drop(broken_tx);
    ctx.cancel_rx = None;
    let err = engine.run(task(), &ctx).await.unwrap_err();
    assert!(err.to_string().contains("closed before Done"));
    assert!(!log.all_events().await.unwrap().iter().any(|event| matches!(
        event.payload,
        EventPayload::ModelResponse { .. } | EventPayload::ToolCall { .. }
    )));
    assert_eq!(*executions.lock().unwrap(), 0);

    for text in ["recovered", "duplicate terminal"] {
        success_tx.send(Ok(LlmStreamChunk::Done(text_resp(text)))).await.unwrap();
    }
    assert_eq!(engine.run(task(), &ctx).await.unwrap().final_output, "recovered");
    let head = log.head().await.unwrap().unwrap();
    let lineage = log.lineage(&head).await.unwrap();
    let responses: Vec<_> = lineage.iter().filter_map(|event| {
        if let EventPayload::ModelResponse { content, .. } = &event.payload {
            Some(content.as_str())
        } else {
            None
        }
    }).collect();
    assert_eq!(responses, ["recovered"]);
}

#[tokio::test]
async fn length_stop_never_dispatches_truncated_tool_calls() {
    let executions = Arc::new(Mutex::new(0));
    let mut tools = ToolRegistry::new();
    tools.register_builtin(Arc::new(CountingTool {
        name: "count".to_owned(),
        executions: executions.clone(),
    })).unwrap();
    let mut truncated = tool_resp(vec![ToolCallSpec::new(
        ToolCallId::from_string("cut"),
        "count",
        json!(r#"{"p":"#),
    )]);
    truncated.finish_reason = FinishReason::Length;
    let llm = Arc::new(ScriptedMockLlm::new(vec![truncated, text_resp("recovered")]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        Arc::new(PluginManager::new(0)),
        Arc::new(RwLock::new(tools)),
    );
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let result = engine.run(make_task("run", BudgetLimits::default()), &make_ctx(session)).await.unwrap();
    assert_eq!(result.final_output, "recovered");
    assert_eq!(*executions.lock().unwrap(), 0);
    assert!(llm.requests()[1].messages.iter().any(|message| {
        message.role == Role::Tool && message.content.contains("output limit")
    }));
}

#[tokio::test]
async fn truncated_tool_hint_stays_in_tool_result_without_contaminating_assistant_history() {
    let executions = Arc::new(Mutex::new(0));
    let mut tools = ToolRegistry::new();
    tools
        .register_builtin(Arc::new(CountingTool {
            name: "count".to_owned(),
            executions: executions.clone(),
        }))
        .unwrap();
    let mut truncated = tool_resp(vec![ToolCallSpec::new(
        ToolCallId::from_string("cut-1"),
        "count",
        json!({ "__qioqio_output_truncated": true }),
    )]);
    truncated.finish_reason = FinishReason::Length;
    truncated.content = "[output_ceiling:truncated]\noutput_limit_tokens=1024\ntools=count\n\
        The tool call(s) in this response were cut off by the model's per-response output limit."
        .to_owned();
    let llm = Arc::new(ScriptedMockLlm::new(vec![truncated, text_resp("recovered")]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        Arc::new(PluginManager::new(0)),
        Arc::new(RwLock::new(tools)),
    );
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let result = engine
        .run(make_task("run", BudgetLimits::default()), &make_ctx(session))
        .await
        .unwrap();
    assert_eq!(result.final_output, "recovered");
    assert_eq!(*executions.lock().unwrap(), 0);
    let second_req = &llm.requests()[1];
    assert!(
        second_req.messages.iter().all(|m| {
            m.role != Role::Assistant
                || (!m.content.contains("[output_ceiling:truncated]")
                    && m.tool_calls
                        .iter()
                        .all(|tc| tc.arguments.get("__qioqio_output_truncated").is_none()))
        }),
        "assistant history must never retain synthetic truncation text or sentinel args: {:?}",
        second_req.messages
    );
    assert!(second_req.messages.iter().any(|m| {
        m.role == Role::Tool
            && m.content.contains("output_limit_tokens=1024")
            && m.content.contains("output limit")
    }));
}

#[tokio::test]
async fn imitated_truncated_sentinel_calls_are_blocked_and_circuit_break_after_three_steps() {
    let executions = Arc::new(Mutex::new(0));
    let mut tools = ToolRegistry::new();
    tools
        .register_builtin(Arc::new(CountingTool {
            name: "count".to_owned(),
            executions: executions.clone(),
        }))
        .unwrap();
    let make_imitated = |id: &str| {
        let mut r = tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string(id),
            "count",
            json!({ "__qioqio_output_truncated": true }),
        )]);
        r.finish_reason = FinishReason::ToolCalls;
        r.content = "[output_ceiling:truncated]\noutput_limit_tokens=1024\ntools=count".to_owned();
        r
    };
    let llm = Arc::new(ScriptedMockLlm::new(vec![
        make_imitated("im-1"),
        make_imitated("im-2"),
        make_imitated("im-3"),
        text_resp("should never reach 4th step"),
    ]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        Arc::new(PluginManager::new(0)),
        Arc::new(RwLock::new(tools)),
    );
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let err = engine
        .run(make_task("run", BudgetLimits::default()), &make_ctx(session))
        .await
        .expect_err("3 consecutive imitated truncation steps must trip circuit breaker");
    assert!(
        err.to_string().contains("[permanent:output_ceiling]"),
        "expected output_ceiling circuit breaker error, got: {err}"
    );
    assert_eq!(*executions.lock().unwrap(), 0, "imitated sentinel tool call must never execute");
    assert_eq!(llm.requests().len(), 3, "must stop at 3rd consecutive imitated step");
}

struct CountingTool {
    name: String,
    executions: Arc<Mutex<usize>>,
}

#[async_trait]
impl Tool for CountingTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(&self.name, "counts executions", BTreeMap::new())
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        *self.executions.lock().unwrap() += 1;
        Ok(ToolOutput::ok("executed"))
    }
}

#[tokio::test]
async fn after_model_retry_with_tool_calls_leaves_no_dangling_tool_calls() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));

    let tool_execs = Arc::new(Mutex::new(0usize));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(CountingTool {
        name: "alpha".to_owned(),
        executions: Arc::clone(&tool_execs),
    }))
    .unwrap();
    reg.register_builtin(Arc::new(CountingTool {
        name: "beta".to_owned(),
        executions: Arc::clone(&tool_execs),
    }))
    .unwrap();

    let plugins = Arc::new(PluginManager::new(2));
    plugins
        .mount(
            Arc::new(RejectFirstAfterModelPlugin {
                meta: PluginMetadata {
                    id: "am-retry".to_owned(),
                    name: "am-retry".to_owned(),
                    version: "0.1.0".to_owned(),
                    durability: Durability::Substrate,
                    description: "rejects first model response".to_owned(),
                },
                attempts: Arc::new(Mutex::new(0)),
                feedback: "invalid tool arguments, retry".to_owned(),
            }),
            &mut reg,
        )
        .unwrap();

    let c1 = ToolCallId::from_string("call-a");
    let c2 = ToolCallId::from_string("call-b");
    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![
            ToolCallSpec::new(c1.clone(), "alpha", json!({"n": 1})),
            ToolCallSpec::new(c2.clone(), "beta", json!({"n": 2})),
        ]),
        text_resp("recovered without invalid tool call"),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        plugins,
        Arc::new(RwLock::new(reg)),
    );
    let outcome = engine
        .run(
            make_task("run task", BudgetLimits::default()),
            &make_ctx(session.clone()),
        )
        .await
        .unwrap();

    assert!(outcome.verified);
    assert_eq!(session.status().await, SessionStatus::Completed);
    assert_eq!(*tool_execs.lock().unwrap(), 0);

    let reqs = llm.requests();
    assert_eq!(reqs.len(), 2);
    let retry_msgs = &reqs[1].messages;
    let roles: Vec<Role> = retry_msgs.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        vec![Role::User, Role::Assistant, Role::Tool, Role::Tool, Role::User]
    );

    // Verify no Assistant(tool_calls) is followed by a non-Tool message without matching ToolResults
    for (idx, msg) in retry_msgs.iter().enumerate() {
        if msg.role == Role::Assistant && !msg.tool_calls.is_empty() {
            let expected_ids: Vec<&ToolCallId> =
                msg.tool_calls.iter().map(|c| &c.call_id).collect();
            let mut seen_ids = Vec::new();
            for next_msg in &retry_msgs[idx + 1..] {
                if next_msg.role != Role::Tool {
                    break;
                }
                seen_ids.push(
                    next_msg
                        .tool_call_id
                        .as_ref()
                        .expect("tool result must carry tool_call_id"),
                );
            }
            assert_eq!(seen_ids, expected_ids);
        }
    }

    assert_eq!(retry_msgs[2].content, "Rejected by after_model hook");
    assert_eq!(retry_msgs[3].content, "Rejected by after_model hook");
    assert_eq!(retry_msgs[4].content, "invalid tool arguments, retry");

    let events = log.all_events().await.unwrap();
    let responses: Vec<_> = events.iter().filter_map(|event| match &event.payload {
        EventPayload::ModelResponse { content, .. } => Some(content.as_str()),
        _ => None,
    }).collect();
    assert_eq!(responses, ["recovered without invalid tool call"]);
    let rejected_results: Vec<_> = events
        .iter()
        .filter(|e| {
            matches!(
                &e.payload,
                EventPayload::ToolResult { output, .. }
                    if output.is_error && output.content == "Rejected by after_model hook"
            )
        })
        .collect();
    assert_eq!(rejected_results.len(), 2);
}

struct OverflowOnceLlm {
    calls: Arc<Mutex<Vec<usize>>>,
    fail_on_call: usize,
    always_fail: bool,
    tool_calls_first: bool,
}

#[async_trait]
impl LlmProvider for OverflowOnceLlm {
    fn provider_id(&self) -> &str {
        "overflow-mock"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        panic!("engine must consume stream()")
    }

    async fn stream(&self, request: LlmRequest) -> CoreResult<crate::LlmStream> {
        let mut guard = self.calls.lock().unwrap();
        let n = guard.len() + 1;
        guard.push(request.messages.len());
        drop(guard);

        let (tx, rx) = tokio::sync::mpsc::channel(4);
        if self.always_fail && n >= self.fail_on_call {
            return Err(CoreError::Model(
                "HTTP 413 Payload Too Large: prompt is too long for context window".to_owned(),
            ));
        }
        if n == self.fail_on_call {
            return Err(CoreError::Model(
                "HTTP 413 Payload Too Large: prompt is too long (context_length_exceeded)"
                    .to_owned(),
            ));
        }
        if self.tool_calls_first && n < self.fail_on_call {
            let call = ToolCallSpec::new(
                ToolCallId::from_string(format!("tc_{n}")),
                "count",
                serde_json::json!({}),
            );
            let _ = tx.try_send(Ok(LlmStreamChunk::Done(LlmResponse {
                model: request.model,
                content: format!("step {n}"),
                reasoning_content: None,
                tool_calls: vec![call],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            })));
        } else {
            let _ = tx.try_send(Ok(LlmStreamChunk::Done(LlmResponse {
                model: request.model,
                content: "recovered after reactive 413 compaction".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })));
        }
        Ok(rx)
    }
}

#[tokio::test]
async fn reactive_413_prompt_too_long_compacts_and_retries_transparently() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let llm = Arc::new(OverflowOnceLlm {
        calls: calls.clone(),
        fail_on_call: 4,
        always_fail: false,
        tool_calls_first: true,
    });
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut tools = ToolRegistry::new();
    tools
        .register_builtin(Arc::new(CountingTool {
            name: "count".to_owned(),
            executions: Arc::new(Mutex::new(0)),
        }))
        .unwrap();
    // Simulate production profile setting (compaction_keep_recent = 20 > active messages 7):
    // reactive 413 compaction must anchor to active messages.len() and still shrink & recover.
    let cfg = EngineConfig {
        compaction_keep_recent: 20,
        ..EngineConfig::default()
    };
    assert!(
        !is_prompt_too_long_error(&CoreError::Model(
            "HTTP 429 Too Many Requests: rate limit exceeded, retry after 413 ms".to_owned()
        )),
        "rate-limit error mentioning 413 ms must not be misclassified as 413 overflow"
    );
    assert!(is_prompt_too_long_error(&CoreError::Model(
        "upstream failed with status=413".to_owned()
    )));
    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(tools)),
    )
    .with_config(cfg);
    let ctx = make_ctx(session);
    let task = make_task("investigate large corpus", BudgetLimits::default());
    let out = engine.run(task, &ctx).await.unwrap();
    assert_eq!(out.final_output, "recovered after reactive 413 compaction");

    let recorded = calls.lock().unwrap().clone();
    // Call 1..3 build 7 messages; call 4 hits 413; reactive compaction shrinks to 3 msgs; call 5 succeeds.
    assert_eq!(recorded.len(), 5, "calls={recorded:?}");
    assert!(
        recorded[4] < recorded[3],
        "retried request must have fewer messages after reactive compaction: {recorded:?}"
    );
    let events = log.all_events().await.unwrap();
    let ckpts = events
        .iter()
        .filter(|e| matches!(e.payload, EventPayload::CompactionCheckpoint { .. }))
        .count();
    assert_eq!(ckpts, 1, "expected exactly 1 committed CompactionCheckpoint");
}

#[tokio::test]
async fn reactive_413_fails_closed_after_bounded_attempts() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let llm = Arc::new(OverflowOnceLlm {
        calls: calls.clone(),
        fail_on_call: 4,
        always_fail: true,
        tool_calls_first: true,
    });
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut tools = ToolRegistry::new();
    tools
        .register_builtin(Arc::new(CountingTool {
            name: "count".to_owned(),
            executions: Arc::new(Mutex::new(0)),
        }))
        .unwrap();
    let cfg = EngineConfig {
        compaction_keep_recent: 6,
        ..EngineConfig::default()
    };
    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(tools)),
    )
    .with_config(cfg);
    let ctx = make_ctx(session);
    let err = engine
        .run(make_task("overflow forever", BudgetLimits::default()), &ctx)
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Model(ref m) if m.contains("413")));
    let recorded = calls.lock().unwrap().clone();
    assert!(
        recorded.len() <= 6,
        "must fail closed within 2 reactive retries without infinite loop: {recorded:?}"
    );
}
