use super::*;

#[tokio::test]
async fn compact_messages_emits_checkpoint_and_preserves_pinned_constraints() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        vec!["NEVER_READ_DOT_ENV".to_owned()],
    ));
    let e1 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("agent-1"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "u1".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();

    let reg = ToolRegistry::new();
    let plugins = Arc::new(PluginManager::new(2));
    let llm = Arc::new(ScriptedMockLlm::new(vec![]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        plugins,
        Arc::new(RwLock::new(reg)),
    )
    .with_config(EngineConfig {
        compaction_message_threshold: Some(2),
        compaction_keep_recent: 1,
        compaction_target_tokens: 500,
        ..Default::default()
    });

    let plugin_ctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("agent-1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session: session.clone(),
        event_log: log.clone(),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    let mut msgs = vec![
        ChatMessage::user("m1"),
        ChatMessage::assistant("m2"),
        ChatMessage::user("m3"),
    ];
    engine
        .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs)
        .await
        .unwrap();

    assert_eq!(msgs.len(), 3);
    assert!(msgs[0].content.contains("NEVER_READ_DOT_ENV"));
    assert!(msgs[1].content.contains("Compacted 2 earlier messages."));
    assert_eq!(msgs[2].content, "m3");

    let events = log.all_events().await.unwrap();
    assert_eq!(events.len(), 2);
    assert!(matches!(
        &events[1].payload,
        EventPayload::CompactionCheckpoint { pruned_up_to, .. } if pruned_up_to == &e1
    ));
}

#[tokio::test]
async fn compact_messages_never_orphans_tool_results_with_keep_recent() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let reg = ToolRegistry::new();
    let plugins = Arc::new(PluginManager::new(2));
    let llm = Arc::new(ScriptedMockLlm::new(vec![]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        plugins,
        Arc::new(RwLock::new(reg)),
    )
    .with_config(EngineConfig {
        compaction_message_threshold: None,
        compaction_keep_recent: 2,
        compaction_target_tokens: 500,
        ..Default::default()
    });

    let plugin_ctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("agent-1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session: session.clone(),
        event_log: log.clone(),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    let c1 = ToolCallId::from_string("c1");
    let c2 = ToolCallId::from_string("c2");
    let assistant_calls = ChatMessage::assistant_tool_calls(
        "",
        vec![
            ToolCallSpec::new(c1.clone(), "t1", json!({})),
            ToolCallSpec::new(c2.clone(), "t2", json!({})),
        ],
    );
    let t1 = ChatMessage::tool_result(c1, "t1", "ok1");
    let t2 = ChatMessage::tool_result(c2, "t2", "ok2");

    // Case 1: [Assistant(tool_calls), Tool, Tool] with keep_recent = 2 -> split_at walks back to 0 -> no-op.
    let mut msgs_no_prefix = vec![assistant_calls.clone(), t1.clone(), t2.clone()];
    engine
        .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs_no_prefix)
        .await
        .unwrap();
    assert_eq!(
        msgs_no_prefix
            .iter()
            .map(|m| m.role)
            .collect::<Vec<_>>(),
        vec![Role::Assistant, Role::Tool, Role::Tool]
    );
    assert!(log.all_events().await.unwrap().is_empty());

    // Case 2: [User, Assistant(tool_calls), Tool, Tool] with keep_recent = 2 -> keeps Assistant+Tool+Tool intact.
    let mut msgs_with_prefix = vec![ChatMessage::user("early"), assistant_calls, t1, t2];
    engine
        .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs_with_prefix)
        .await
        .unwrap();
    let roles: Vec<Role> = msgs_with_prefix.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        vec![Role::System, Role::Assistant, Role::Tool, Role::Tool]
    );
    assert!(msgs_with_prefix[0].content.contains("Compacted 1 earlier messages."));
    assert_eq!(log.all_events().await.unwrap().len(), 1);
}

#[tokio::test]
async fn compaction_message_threshold_skips_non_shrinking_recompaction() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        vec!["PINNED_RULE".to_owned()],
    ));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "read".to_owned(),
        safe: true,
    }))
    .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c1"),
            "read",
            json!({}),
        )]),
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c2"),
            "read",
            json!({}),
        )]),
        text_resp("done"),
    ]));

    // With pinned_constraints non-empty + keep_recent = 1, compacted size is 3.
    // At messages.len() == 3 (> threshold 2), compaction would produce 3 messages (non-shrinking), so it skips.
    // At messages.len() == 5 (> threshold 2), compaction shrinks 5 -> 3 (1 checkpoint).
    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(reg)),
    )
    .with_config(EngineConfig {
        compaction_message_threshold: Some(2),
        compaction_keep_recent: 1,
        compaction_target_tokens: 500,
        ..Default::default()
    });

    let outcome = engine
        .run(make_task("go", BudgetLimits::default()), &make_ctx(session))
        .await
        .unwrap();
    assert!(outcome.verified);

    let checkpoints: Vec<_> = log
        .all_events()
        .await
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.payload, EventPayload::CompactionCheckpoint { .. }))
        .collect();
    assert_eq!(checkpoints.len(), 1);
}

#[tokio::test]
async fn compaction_token_threshold_is_opt_in_and_strictly_exceeded() {
    let prompt = "旧上下文".repeat(100);
    let latest = ChatMessage::user("Keep this steering message.");
    let task = make_task(&prompt, BudgetLimits::default());
    let threshold = estimate_input_tokens(
        &task.static_system_prefix,
        &[ChatMessage::user(&prompt), latest.clone()],
        [],
    );

    for (ceiling, compacted) in [
        (None, false),
        (Some(threshold), false),
        (Some(threshold - 1), true),
    ] {
        let log = Arc::new(InMemoryEventLog::new());
        let session = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            vec!["Keep pinned rules".to_owned()],
        ));
        session
            .push_steering(SteeringMessage::new(&latest.content, "user"))
            .await
            .unwrap();
        let llm = Arc::new(ScriptedMockLlm::new(vec![text_resp("done")]));
        let engine = HarnessEngine::with_default_dispatcher(
            llm.clone(),
            Arc::new(PluginManager::new(2)),
            Arc::new(RwLock::new(ToolRegistry::new())),
        )
        .with_config(EngineConfig {
            compaction_message_threshold: Some(40),
            compaction_token_threshold: ceiling,
            compaction_keep_recent: 0,
            ..Default::default()
        });

        engine.run(task.clone(), &make_ctx(session)).await.unwrap();
        let requests = llm.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].messages.last(), Some(&latest));
        let events = log.all_events().await.unwrap();
        let checkpoints: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::CompactionCheckpoint { kept_messages, .. } => Some(kept_messages),
                _ => None,
            })
            .collect();
        if compacted {
            assert_eq!(checkpoints.len(), 1);
            assert_eq!(checkpoints[0], std::slice::from_ref(&latest));
            assert!(requests[0].messages[0].content.contains("Keep pinned rules"));
            assert!(requests[0].messages[1].content.contains("Compaction summary:"));
            assert!(
                requests[0].messages.len() > 2,
                "can shrink tokens while growing the count"
            );
        } else {
            assert!(checkpoints.is_empty());
            assert_eq!(requests[0].messages[0].content, prompt);
        }
    }
}

#[tokio::test]
async fn token_compaction_preserves_recent_tool_pairs_and_skips_non_shrinking_projection() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        vec![],
    ));
    let tool = Arc::new(SimpleTool {
        name: "read".to_owned(),
        safe: true,
    });
    let mut registry = ToolRegistry::new();
    registry.register_builtin(tool).unwrap();
    let old_call = ToolCallSpec::new(
        ToolCallId::from_string("old-call"),
        "read",
        json!({"query": "検索🧪".repeat(100)}),
    );
    let new_call = ToolCallSpec::new(
        ToolCallId::from_string("new-call"),
        "read",
        json!({}),
    );
    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![old_call]),
        tool_resp(vec![new_call.clone()]),
        text_resp("done"),
    ]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(registry)),
    )
    .with_config(EngineConfig {
        compaction_token_threshold: Some(100),
        compaction_keep_recent: 1,
        ..Default::default()
    });

    engine
        .run(make_task("go", BudgetLimits::default()), &make_ctx(session))
        .await
        .unwrap();
    let requests = llm.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].messages[0], ChatMessage::user("go"));
    let messages = &requests[2].messages;
    assert_eq!(messages.len(), 3);
    assert!(messages[0].content.contains("Compaction summary:"));
    assert_eq!(messages[1].tool_calls, vec![new_call.clone()]);
    assert_eq!(messages[2].tool_call_id.as_ref(), Some(&new_call.call_id));
    let events = log.all_events().await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::CompactionCheckpoint { .. }))
            .count(),
        1
    );
}


#[tokio::test]
async fn compact_messages_with_keep_recent_zero_does_not_panic() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "read".to_owned(),
        safe: true,
    }))
    .unwrap();

    let plugins = Arc::new(PluginManager::new(2));
    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c_run"),
            "read",
            json!({}),
        )]),
        text_resp("finished"),
    ]));
    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        plugins,
        Arc::new(RwLock::new(reg)),
    )
    .with_config(EngineConfig {
        compaction_message_threshold: Some(1),
        compaction_keep_recent: 0,
        compaction_target_tokens: 500,
        ..Default::default()
    });

    let plugin_ctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("agent-1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session: session.clone(),
        event_log: log.clone(),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    // 1. Plain conversation messages with keep_recent = 0
    let mut msgs = vec![ChatMessage::user("u1"), ChatMessage::assistant("a1")];
    engine
        .compact_messages(&plugin_ctx, session.as_ref(), &mut msgs)
        .await
        .unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].role, Role::System);
    assert!(msgs[0].content.contains("Compacted 2 earlier messages."));

    // 2. Trailing tool_calls + tool_result with keep_recent = 0
    let c1 = ToolCallId::from_string("c1");
    let mut tool_msgs = vec![
        ChatMessage::user("u1"),
        ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCallSpec::new(c1.clone(), "read", json!({}))],
        ),
        ChatMessage::tool_result(c1, "read", "ok"),
    ];
    engine
        .compact_messages(&plugin_ctx, session.as_ref(), &mut tool_msgs)
        .await
        .unwrap();
    assert_eq!(tool_msgs.len(), 1);
    assert_eq!(tool_msgs[0].role, Role::System);
    assert!(tool_msgs[0].content.contains("Compacted 3 earlier messages."));

    // 3. Empty message slice with keep_recent = 0 is a clean no-op
    let mut empty_msgs: Vec<ChatMessage> = Vec::new();
    engine
        .compact_messages(&plugin_ctx, session.as_ref(), &mut empty_msgs)
        .await
        .unwrap();
    assert!(empty_msgs.is_empty());

    // 4. End-to-end inside HarnessEngine::run with threshold=1 and keep_recent=0
    let outcome = engine
        .run(make_task("go", BudgetLimits::default()), &make_ctx(session))
        .await
        .unwrap();
    assert!(outcome.verified);
}

#[tokio::test]
async fn run_with_initial_messages_accounts_for_history_and_compacts_without_dropping() {
    struct SummaryCapturingPlugin {
        meta: PluginMetadata,
        seen_messages: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl HarnessPlugin for SummaryCapturingPlugin {
        fn metadata(&self) -> &PluginMetadata {
            &self.meta
        }

        async fn pre_compact(
            &self,
            _ctx: &PluginContext,
            compact_ctx: &mut CompactContext,
        ) -> CoreResult<HookDecision> {
            let mut guard = self.seen_messages.lock().unwrap();
            *guard = compact_ctx
                .messages
                .iter()
                .map(|m| m.content.clone())
                .collect();
            compact_ctx.compacted_summary = Some("Prior foothold: token=FOO_BAR_99".to_owned());
            Ok(HookDecision::Continue)
        }
    }

    let seen_compact = Arc::new(std::sync::Mutex::new(Vec::new()));
    let plugins = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    plugins
        .mount(
            Arc::new(SummaryCapturingPlugin {
                meta: PluginMetadata {
                    id: "test-compact-capture".to_owned(),
                    name: "test-compact-capture".to_owned(),
                    version: "0.1.0".to_owned(),
                    durability: Durability::Capability,
                    description: "captures pre_compact input messages".to_owned(),
                },
                seen_messages: Arc::clone(&seen_compact),
            }),
            &mut reg,
        )
        .unwrap();

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        vec![],
    ));
    let llm = Arc::new(ScriptedMockLlm::new(vec![LlmResponse {
        model: "mock".to_owned(),
        content: "continued ok".to_owned(),
        reasoning_content: None,
        tool_calls: vec![],
        usage: TokenUsage::default(),
        finish_reason: FinishReason::Stop,
        opaque_state: None,
    }]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        plugins,
        Arc::new(RwLock::new(reg)),
    )
    .with_config(EngineConfig {
        compaction_token_threshold: Some(15),
        compaction_keep_recent: 1,
        compaction_target_tokens: 64,
        ..Default::default()
    });

    // Prior history pushes total tokens well above threshold=15 while the new prompt alone is tiny.
    let prior = vec![
        ChatMessage::user("PRIOR_STEP_1: discovered foothold token=FOO_BAR_99 ".repeat(4)),
        ChatMessage::assistant("PRIOR_REPLY_1: confirmed admin session cookie ".repeat(4)),
    ];
    let outcome = engine
        .run_with_initial_messages(
            make_task("continue", BudgetLimits::default()),
            prior,
            &make_ctx(session),
        )
        .await
        .unwrap();
    assert!(outcome.verified);

    // pre_compact must have received the prior_history messages (not skipped or dropped).
    let captured = seen_compact.lock().unwrap().clone();
    assert!(
        captured.iter().any(|c| c.contains("PRIOR_STEP_1")),
        "pre_compact must observe prior_history; got {captured:?}"
    );
    assert!(
        captured.iter().any(|c| c.contains("PRIOR_REPLY_1")),
        "pre_compact must observe prior assistant reply; got {captured:?}"
    );

    // The LLM request must carry the summarized prior foothold + the new prompt.
    let reqs = llm.requests();
    assert_eq!(reqs.len(), 1);
    assert!(
        reqs[0]
            .messages
            .iter()
            .any(|m| m.role == Role::System && m.content.contains("Prior foothold: token=FOO_BAR_99")),
        "LLM request must contain compacted prior history summary; got {:?}",
        reqs[0].messages
    );
    assert!(
        reqs[0]
            .messages
            .iter()
            .any(|m| m.role == Role::User && m.content == "continue"),
        "LLM request must retain current prompt"
    );
}

#[tokio::test]
async fn compaction_strips_unsigned_reasoning_from_kept_tail_and_prevents_thrashing() {
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        vec![],
    ));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "read".to_owned(),
        safe: true,
    }))
    .unwrap();

    // Step 1 produces a huge unsigned reasoning_content; steps 2..4 are normal small tool steps.
    let huge_reasoning = "Actually, let me reconsider this branch. ".repeat(400);
    let llm = Arc::new(ScriptedMockLlm::new(vec![
        LlmResponse {
            model: "mock".to_owned(),
            content: String::new(),
            reasoning_content: Some(huge_reasoning),
            tool_calls: vec![ToolCallSpec::new(
                ToolCallId::from_string("c1"),
                "read",
                json!({}),
            )],
            usage: TokenUsage::default(),
            finish_reason: FinishReason::ToolCalls,
            opaque_state: None,
        },
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c2"),
            "read",
            json!({}),
        )]),
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c3"),
            "read",
            json!({}),
        )]),
        text_resp("done"),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(reg)),
    )
    .with_config(EngineConfig {
        // Large enough for normal small steps, far below the 16k-char reasoning spike.
        compaction_token_threshold: Some(1_000),
        compaction_keep_recent: 4,
        ..Default::default()
    });

    let outcome = engine
        .run(make_task("start task", BudgetLimits::default()), &make_ctx(session))
        .await
        .unwrap();
    assert!(outcome.verified);

    let events = log.all_events().await.unwrap();
    let checkpoints: Vec<_> = events
        .iter()
        .filter_map(|ev| match &ev.payload {
            EventPayload::CompactionCheckpoint { kept_messages, .. } => Some(kept_messages),
            _ => None,
        })
        .collect();
    assert_eq!(
        checkpoints.len(),
        1,
        "compaction must fire once and stop thrashing once unsigned reasoning is stripped"
    );
    assert!(
        checkpoints[0]
            .iter()
            .all(|msg| msg.reasoning_content.is_none()),
        "kept_messages persisted in CompactionCheckpoint must strip unsigned reasoning_content"
    );
}

#[tokio::test]
async fn compaction_backoff_prevents_thrashing_when_indivisible_tail_exceeds_threshold() {
    struct BigOutputTool;
    #[async_trait]
    impl Tool for BigOutputTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new("big_read", "returns a large output", BTreeMap::new())
        }
        async fn execute(
            &self,
            _input: serde_json::Value,
            _ctx: &ToolContext,
        ) -> CoreResult<ToolOutput> {
            Ok(ToolOutput::ok("X".repeat(4_000)))
        }
    }

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        vec![],
    ));
    let mut reg = ToolRegistry::new();
    reg.register_builtin(Arc::new(BigOutputTool)).unwrap();
    reg.register_builtin(Arc::new(SimpleTool {
        name: "ping".to_owned(),
        safe: true,
    }))
    .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c_big"),
            "big_read",
            json!({}),
        )]),
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c_p1"),
            "ping",
            json!({}),
        )]),
        tool_resp(vec![ToolCallSpec::new(
            ToolCallId::from_string("c_p2"),
            "ping",
            json!({}),
        )]),
        text_resp("finished"),
    ]));

    let engine = HarnessEngine::with_default_dispatcher(
        llm,
        Arc::new(PluginManager::new(2)),
        Arc::new(RwLock::new(reg)),
    )
    .with_config(EngineConfig {
        // Threshold is smaller than the 4000-char (~1000-token) big_read tool output, so the
        // single indivisible [Assistant, Tool(big_read)] group alone exceeds threshold.
        compaction_token_threshold: Some(600),
        compaction_keep_recent: 4,
        ..Default::default()
    });

    let outcome = engine
        .run(make_task("inspect", BudgetLimits::default()), &make_ctx(session))
        .await
        .unwrap();
    assert!(outcome.verified);

    let ckpt_count = log
        .all_events()
        .await
        .unwrap()
        .iter()
        .filter(|ev| matches!(ev.payload, EventPayload::CompactionCheckpoint { .. }))
        .count();
    assert_eq!(
        ckpt_count, 1,
        "anti-thrashing floor must avoid re-compacting on every tiny step when indivisible tail exceeds threshold"
    );
}
