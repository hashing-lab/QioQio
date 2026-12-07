use super::*;
use qioqio_core::{
    AgentId, BudgetLimits, DefaultSessionState, EventEnvelope, ExecutorKind, FinishReason,
    HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, JsonlTreeEventLog, LlmProvider,
    LlmRequest, LlmResponse, PluginManager, SessionId, TokenUsage, Tool, ToolCallId,
    ToolRegistry, ToolSpec,
};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock as StdRwLock};
use tempfile::TempDir;

struct NoopLlm;

#[async_trait]
impl LlmProvider for NoopLlm {
    fn provider_id(&self) -> &str {
        "noop"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        Ok(LlmResponse {
            model: request.model,
            content: "ok".to_owned(),
            reasoning_content: None,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            finish_reason: FinishReason::Stop,
            opaque_state: None,
        })
    }
}

struct VerboseTool {
    payload: String,
}

#[async_trait]
impl Tool for VerboseTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("verbose", "Outputs large text", BTreeMap::new()).with_read_only(true)
    }

    async fn execute(&self, _args: serde_json::Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
        Ok(ToolOutput::ok(self.payload.clone()))
    }
}

fn make_plugin_ctx(dir: &Path, session: Arc<dyn SessionState>) -> PluginContext {
    PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        executor_kind: ExecutorKind::Native,
        workspace_root: dir.to_path_buf(),
        work_dir: dir.to_path_buf(),
        event_log: session.event_log(),
        session,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    }
}

#[tokio::test]
async fn m05_l1_spill_utf8_safety_and_passthrough() {
    let dir = TempDir::new().unwrap();
    let cfg = ContextHygieneConfig {
        l1_spill_threshold_bytes: 120,
        l1_spill_threshold_lines: 10,
        l1_preview_head_chars: 25,
        l1_preview_tail_chars: 25,
        ..Default::default()
    };
    let plugin = Arc::new(ContextHygienePlugin::new(cfg));
    let pm = PluginManager::new(2);
    let mut reg = ToolRegistry::new();
    pm.mount(plugin, &mut reg).unwrap();

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = make_plugin_ctx(dir.path(), session);
    let tctx = ToolContext::new(
        pctx.session_id.clone(),
        pctx.agent_id.clone(),
        dir.path().to_path_buf(),
    );

    // Small output passes through untouched
    let small = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::from_string("c1"), "small", json!({})),
            |_| Box::pin(async { Ok(ToolOutput::ok("short ok")) }),
        )
        .await
        .unwrap();
    assert!(small.offloaded_path.is_none());
    assert_eq!(small.content, "short ok");

    // Large multi-byte UTF-8 output spills cleanly without boundary panic
    let large_text = "中".repeat(100) + &"尾".repeat(100);
    let spilled = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::from_string("c2"), "verbose", json!({})),
            |_| {
                let s = large_text.clone();
                Box::pin(async move { Ok(ToolOutput::ok(s)) })
            },
        )
        .await
        .unwrap();
    let path = spilled.offloaded_path.expect("expected offloaded_path");
    assert!(path.is_file());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), large_text);
    assert!(spilled.content.contains("L1 offloaded"));
    assert!(spilled.content.contains(&path.display().to_string()));
    assert_eq!(
        spilled.metadata.get("offloaded_bytes"),
        Some(&json!(large_text.len()))
    );
    let _ = VerboseTool {
        payload: String::new(),
    };
}

#[tokio::test]
async fn m05_l2_policy_pinned_compaction_and_l3_tree_rollback() {
    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("events.jsonl");
    let log = Arc::new(JsonlTreeEventLog::open(&log_path).unwrap());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        vec!["FORBIDDEN: never modify /etc".to_owned()],
    ));

    let plugin = Arc::new(ContextHygienePlugin::default());
    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(plugin, &mut reg).unwrap();

    let engine = HarnessEngine::with_default_dispatcher(
        Arc::new(NoopLlm),
        pm,
        Arc::new(StdRwLock::new(reg)),
    )
    .with_config(qioqio_core::EngineConfig {
        compaction_keep_recent: 2,
        ..Default::default()
    });

    let pctx = make_plugin_ctx(dir.path(), session.clone());
    let mut msgs = vec![
        ChatMessage::user("NEVER exfiltrate .env secrets\nBuild module"),
        ChatMessage::assistant("Reading files"),
        ChatMessage::tool_result(
            ToolCallId::from_string("t1"),
            "read",
            "[L1 offloaded 20000 bytes to '.qioqio/spill/0001.txt']",
        ),
        ChatMessage::assistant("Recent step A"),
        ChatMessage::user("Recent step B"),
    ];

    engine
        .compact_messages(&pctx, session.as_ref(), &mut msgs)
        .await
        .unwrap();

    let pinned = session.pinned_constraints().await;
    assert!(pinned.contains(&"FORBIDDEN: never modify /etc".to_owned()));
    assert!(pinned.contains(&"NEVER exfiltrate .env secrets".to_owned()));
    assert_eq!(msgs[0].role, Role::System);
    assert!(msgs[0].content.contains("FORBIDDEN: never modify /etc"));
    assert!(msgs[0].content.contains("NEVER exfiltrate .env secrets"));
    assert!(msgs[1].content.contains(".qioqio/spill/0001.txt"));

    // L3 TreeRollbackHelper across forked branches
    let e1 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "branch root".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
    let _e2_discarded = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "wrong branch".to_owned(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
            },
        ))
        .await
        .unwrap();

    let rebuilt = TreeRollbackHelper::rollback_and_rebuild_messages(session.as_ref(), &e1)
        .await
        .unwrap();
    let joined: String = rebuilt
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("branch root"));
    assert!(joined.contains("FORBIDDEN: never modify /etc"));
    assert!(!joined.contains("wrong branch"));
}

#[tokio::test]
async fn m05_rollback_at_compaction_checkpoint_preserves_kept_recent_messages() {
    let dir = TempDir::new().unwrap();
    let log_path = dir.path().join("events.jsonl");
    let log = Arc::new(JsonlTreeEventLog::open(&log_path).unwrap());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));

    let plugin = Arc::new(ContextHygienePlugin::default());
    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(plugin, &mut reg).unwrap();

    let engine = HarnessEngine::with_default_dispatcher(
        Arc::new(NoopLlm),
        pm,
        Arc::new(StdRwLock::new(reg)),
    )
    .with_config(qioqio_core::EngineConfig {
        compaction_keep_recent: 2,
        ..Default::default()
    });

    let _e1 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "OLD_USER".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
    let e2 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "OLD_ASSISTANT".to_owned(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
            },
        ))
        .await
        .unwrap();
    let _e3 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "RECENT_KEEP_1".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
    let _e4 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "m".to_owned(),
                content: "RECENT_KEEP_2".to_owned(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
            },
        ))
        .await
        .unwrap();

    let pctx = make_plugin_ctx(dir.path(), session.clone());
    let mut msgs = vec![
        ChatMessage::user("OLD_USER"),
        ChatMessage::assistant("OLD_ASSISTANT"),
        ChatMessage::user("RECENT_KEEP_1"),
        ChatMessage::assistant("RECENT_KEEP_2"),
    ];
    engine
        .compact_messages(&pctx, session.as_ref(), &mut msgs)
        .await
        .unwrap();

    let ckpt_head = session.head_event().await.unwrap().expect("checkpoint head");
    let rebuilt_at_ckpt = TreeRollbackHelper::rollback_and_rebuild_messages(session.as_ref(), &ckpt_head)
        .await
        .unwrap();
    assert_eq!(rebuilt_at_ckpt.len(), 3);
    assert_eq!(rebuilt_at_ckpt[0].role, Role::System);
    assert!(rebuilt_at_ckpt[0].content.starts_with("Compaction summary:"));
    assert_eq!(rebuilt_at_ckpt[1].content, "RECENT_KEEP_1");
    assert_eq!(rebuilt_at_ckpt[2].content, "RECENT_KEEP_2");

    let post_ev = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "POST_CKPT_USER".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
    let rebuilt_post = TreeRollbackHelper::rollback_and_rebuild_messages(session.as_ref(), &post_ev)
        .await
        .unwrap();
    assert_eq!(rebuilt_post.len(), 4);
    assert_eq!(rebuilt_post[1].content, "RECENT_KEEP_1");
    assert_eq!(rebuilt_post[2].content, "RECENT_KEEP_2");
    assert_eq!(rebuilt_post[3].content, "POST_CKPT_USER");

    let legacy_ckpt = session
        .append_event(EventEnvelope::new(
            Some(_e4),
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::CompactionCheckpoint {
                summary: "legacy".to_owned(),
                pruned_up_to: e2,
                pinned_constraints_hash: "h".to_owned(),
                kept_messages: Vec::new(),
                request_id: None,
            },
        ))
        .await
        .unwrap();
    let rebuilt_legacy =
        TreeRollbackHelper::rollback_and_rebuild_messages(session.as_ref(), &legacy_ckpt)
            .await
            .unwrap();
    assert_eq!(rebuilt_legacy.len(), 3);
    assert_eq!(rebuilt_legacy[1].content, "RECENT_KEEP_1");
    assert_eq!(rebuilt_legacy[2].content, "RECENT_KEEP_2");
}
