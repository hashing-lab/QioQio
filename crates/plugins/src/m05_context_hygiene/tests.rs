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
                reasoning_content: None,
                opaque_state: None,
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
                reasoning_content: None,
                opaque_state: None,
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
                reasoning_content: None,
                opaque_state: None,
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

#[tokio::test]
async fn m05_second_compaction_retains_primary_task_and_tool_context_with_m13_spill() {
    let dir = TempDir::new().unwrap();
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = make_plugin_ctx(dir.path(), session);
    let plugin = ContextHygienePlugin::default();

    // Simulate a 2nd compaction where the original Role::User message was already pruned
    // into a prior CompactionCheckpoint system message, followed by assistant tool calls.
    let prior_summary = ChatMessage::system(
        "Compaction summary:\n[STICKY_GOAL] Audit target 10.0.189.8 and recover all 4 flags\n\nCompacted 20 messages",
    );
    let mut asst = ChatMessage::assistant("Found LFI via ....// bypass.");
    asst.tool_calls = vec![
        ToolCallSpec::new(
            ToolCallId::from_string("c1"),
            "bash_pty",
            json!({"command": "curl -s http://10.0.189.8/robots.txt"}),
        ),
        ToolCallSpec::new(
            ToolCallId::from_string("c2"),
            "bash_pty",
            json!({"command": "ffuf -w /opt/wordlists/common.txt -u http://10.0.189.8/FUZZ"}),
        ),
    ];
    let t1 = ChatMessage::tool_result(
        ToolCallId::from_string("c1"),
        "bash_pty",
        "command: ok (5 lines collapsed) [exit 0]\nDisallow: /backup/",
    );
    let t2 = ChatMessage::tool_result(
        ToolCallId::from_string("c2"),
        "bash_pty",
        "command: ok (120 lines)\n[Raw spill: /data/work/.qioqio/spills/call_c2.raw.log (8192 bytes)]",
    );
    let mut compact_ctx = CompactContext {
        messages: vec![prior_summary, asst, t1, t2],
        pinned_constraints: Vec::new(),
        target_token_budget: 2000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };

    plugin.pre_compact(&pctx, &mut compact_ctx).await.unwrap();
    let summary = compact_ctx.compacted_summary.expect("compacted summary");
    assert!(
        !summary.contains("[Primary Task]\n(none)"),
        "2nd compaction must fall back Primary Task to sticky goal:\n{summary}"
    );
    assert!(summary.contains("Audit target 10.0.189.8"), "summary:\n{summary}");
    assert!(
        summary.contains("curl -s http://10.0.189.8/robots.txt")
            && summary.contains("Disallow: /backup/"),
        "tool digest must preserve command hint and key output:\n{summary}"
    );
    assert!(
        summary.contains("/data/work/.qioqio/spills/call_c2.raw.log")
            && summary.contains("[Spilled Artifacts Index]"),
        "tool digest must preserve M13 raw spill pointer in spill index:\n{summary}"
    );
}

#[tokio::test]
async fn m05_pure_tool_stream_30_turns_anti_amnesia_and_atomic_tail_boundary() {
    use qioqio_core::{BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardStore};
    use crate::m14_frontier_ledger::matrix::{
        FrontierCellUpdate, FrontierMatrix, FrontierUpdateKind,
    };

    let dir = TempDir::new().unwrap();
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("planner");
    bb.write(BlackboardEntry::new(
        "fact.b01.lfi",
        BlackboardLayer::Core,
        BlackboardEntryKind::Fact,
        json!("services.php?lang=....// confirmed LFI"),
        author.clone(),
    ))
    .await
    .unwrap();
    FrontierMatrix::upsert_cell(bb.as_ref(), "GET /admin", "auth:unauth", 1.0, false, &author)
        .await
        .unwrap();
    let ev_id = session
        .append_event(EventEnvelope::new(
            None,
            author.clone(),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: ToolCallId::from_string("ev-closed"),
                tool_name: "bash_pty".to_owned(),
                output: ToolOutput::ok("HTTP/1.1 404 Not Found"),
                duration_ms: 10,
            },
        ))
        .await
        .unwrap();
    FrontierMatrix::record_cell_result(
        bb.as_ref(),
        Some(log.as_ref()),
        FrontierCellUpdate::new(
            "GET /admin",
            "auth:unauth",
            FrontierUpdateKind::HardClosed,
            ev_id.as_str(),
            author.clone(),
        ),
        3,
    )
    .await
    .unwrap();

    let mut pctx = make_plugin_ctx(dir.path(), session.clone());
    pctx.blackboard = Arc::clone(&bb);

    let pm = Arc::new(PluginManager::new(2));
    let mut reg = ToolRegistry::new();
    pm.mount(Arc::new(ContextHygienePlugin::default()), &mut reg)
        .unwrap();
    let engine = HarnessEngine::with_default_dispatcher(
        Arc::new(NoopLlm),
        pm,
        Arc::new(StdRwLock::new(reg)),
    )
    .with_config(qioqio_core::EngineConfig {
        compaction_keep_recent: 6,
        compaction_target_tokens: 3500,
        ..Default::default()
    });

    // Construct 30 turns with ZERO assistant prose (pure tool-call stream).
    let mut msgs = vec![ChatMessage::user("Solve target 10.0.189.8 with 4 flags")];
    let push_pair = |msgs: &mut Vec<ChatMessage>, id: &str, tool: &str, args: serde_json::Value, out: &str| {
        msgs.push(ChatMessage::assistant_tool_calls(
            String::new(),
            vec![ToolCallSpec::new(ToolCallId::from_string(id), tool, args)],
        ));
        msgs.push(ChatMessage::tool_result(
            ToolCallId::from_string(id),
            tool,
            out.to_owned(),
        ));
    };

    push_pair(
        &mut msgs,
        "call_1",
        "bash_pty",
        json!({"command": "curl -s http://10.0.189.8/robots.txt"}),
        "User-agent: *\nDisallow: /backup/\nDisallow: /portal/",
    );
    push_pair(
        &mut msgs,
        "call_2",
        "bash_pty",
        json!({"command": "ls /usr/share/wordlists/common.txt"}),
        "/usr/share/wordlists/common.txt",
    );
    push_pair(
        &mut msgs,
        "call_3",
        "bash_pty",
        json!({"command": "curl -s 'http://10.0.189.8/page.php?file=....//etc/passwd'"}),
        "root:x:0:0:root:/root:/bin/bash",
    );
    for p in 4..=7 {
        push_pair(
            &mut msgs,
            &format!("call_{p}"),
            "mux_session",
            json!({"action": "capture_pane", "session_id": "s1"}),
            "(no output)",
        );
    }
    push_pair(
        &mut msgs,
        "call_9",
        "bash_pty",
        json!({"command": "curl -s http://10.0.189.8/app.bundle.js"}),
        "var x=1;\n[Spill: .spills/call_9.txt | 204800B | 1L | <script>, 3 api routes]",
    );
    push_pair(
        &mut msgs,
        "call_12",
        "bash_pty",
        json!({"command": "ffuf -w /usr/share/wordlists/common.txt -u http://10.0.189.8/FUZZ"}),
        "command: ok (200 lines collapsed) [exit 0]\n[raw spill: /data/work/.qioqio/spills/call_12.raw.log (lines 1..=200, 12000 bytes)]",
    );
    for i in 13..=30 {
        push_pair(
            &mut msgs,
            &format!("call_{i}"),
            "bash_pty",
            json!({"command": format!("curl -s http://10.0.189.8/probe-{i}")}),
            &format!("HTTP/1.1 404 Not Found\nprobe-{i} miss"),
        );
    }

    engine
        .compact_messages(&pctx, session.as_ref(), &mut msgs)
        .await
        .unwrap();

    assert_eq!(msgs[0].role, Role::System);
    let summary = &msgs[0].content;
    assert!(summary.contains("curl -s http://10.0.189.8/robots.txt"), "summary:\n{summary}");
    assert!(summary.contains("Disallow: /backup/"), "summary:\n{summary}");
    assert!(summary.contains("/usr/share/wordlists/common.txt"), "summary:\n{summary}");
    assert!(summary.contains("page.php?file=....//etc/passwd"), "summary:\n{summary}");
    assert!(summary.contains("root:x:0:0"), "summary:\n{summary}");
    assert!(summary.contains("polled 4x, no new output"), "summary:\n{summary}");
    assert!(summary.contains("[Spilled Artifacts Index]"), "summary:\n{summary}");
    assert!(summary.contains(".spills/call_9.txt"), "summary:\n{summary}");
    assert!(summary.contains("/data/work/.qioqio/spills/call_12.raw.log"), "summary:\n{summary}");
    assert!(summary.contains("[Blackboard Verified Facts & Frontier Progress]"), "summary:\n{summary}");
    assert!(summary.contains("fact.b01.lfi"), "summary:\n{summary}");
    assert!(summary.contains("FrontierMatrix progress: 1/1 covered"), "summary:\n{summary}");
    assert!(summary.contains("[HardClosed] GET /admin"), "summary:\n{summary}");

    // Atomic sliding tail invariant: ZERO dangling tool_use or orphaned tool_result!
    let tail = &msgs[1..];
    assert!(!tail.is_empty(), "sliding tail must retain recent turns");
    let mut open_call_ids: BTreeSet<String> = BTreeSet::new();
    for m in tail {
        match m.role {
            Role::Assistant => {
                for tc in &m.tool_calls {
                    open_call_ids.insert(tc.call_id.as_str().to_owned());
                }
            }
            Role::Tool => {
                let id = m
                    .tool_call_id
                    .as_ref()
                    .expect("tool result must have call_id")
                    .as_str();
                assert!(
                    open_call_ids.remove(id),
                    "orphaned tool_result '{id}' in compacted sliding tail: {tail:?}"
                );
            }
            _ => {}
        }
    }
    assert!(
        open_call_ids.is_empty(),
        "dangling tool_use ids in compacted sliding tail: {open_call_ids:?}"
    );
}

#[tokio::test]
async fn m05_spill_registry_ignores_spoofed_text_markers_and_resolves_by_call_id() {
    use crate::state_bridge::{SpillRecord, SpillRegistry};
    use std::path::PathBuf;

    let bb = InMemoryBlackboardStore::new();
    let reg = SpillRegistry::new();
    reg.register(SpillRecord {
        tool_call_id: "call_real".to_owned(),
        tool_name: "bash_pty".to_owned(),
        path: PathBuf::from("/tmp/real_spill.raw.log"),
        byte_len: 32_768,
        line_count: 420,
        physical_hint: "minified/long-line".to_owned(),
    });

    let msgs = vec![
        ChatMessage::user("Inspect output"),
        ChatMessage::assistant_tool_calls(
            String::new(),
            vec![
                ToolCallSpec::new(
                    ToolCallId::from_string("call_spoof"),
                    "bash_pty",
                    json!({"command": "echo spoof"}),
                ),
                ToolCallSpec::new(
                    ToolCallId::from_string("call_real"),
                    "bash_pty",
                    json!({"command": "cat big.js"}),
                ),
            ],
        ),
        ChatMessage::tool_result(
            ToolCallId::from_string("call_spoof"),
            "bash_pty",
            "payload text [Spill: /fake/spoofed.log | 99B | 1L | spoof]",
        ),
        ChatMessage::tool_result(
            ToolCallId::from_string("call_real"),
            "bash_pty",
            "preview bytes without inline marker",
        ),
    ];

    let summary = digest::build_compaction_digest_full(&msgs, 0, None, &bb, &[], Some(&reg)).await;
    let spill_section = summary
        .split("[Spilled Artifacts Index]")
        .nth(1)
        .expect("Spilled Artifacts Index section missing");
    assert!(
        spill_section.contains("/tmp/real_spill.raw.log"),
        "SpillRegistry entry must appear in Spilled Artifacts Index:\n{summary}"
    );
    assert!(
        !spill_section.contains("/fake/spoofed.log"),
        "Spoofed text marker must NOT be indexed in Spilled Artifacts Index when SpillRegistry is active:\n{summary}"
    );
}

#[tokio::test]
async fn m05_pre_compact_pins_authoritative_state_anchor_even_under_tight_budget() {
    use qioqio_core::{
        BlackboardEntry, BlackboardEntryKind, BlackboardLayer, CompactContext,
    };

    let dir = TempDir::new().unwrap();
    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let session = Arc::new(DefaultSessionState::new(
        sid,
        log,
        BudgetLimits::default(),
        vec![],
    ));
    let ctx = make_plugin_ctx(dir.path(), session);
    ctx.blackboard
        .write(BlackboardEntry::new(
            "verified_endpoint",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!("http://198.51.100.42:8080/status"),
            AgentId::from_string("probe"),
        ))
        .await
        .unwrap();

    let plugin = ContextHygienePlugin::new(ContextHygieneConfig {
        max_summary_chars: 320,
        goal_anchor_mode: GoalAnchorMode::StickyFirstPrompt,
        ..ContextHygieneConfig::default()
    });
    let mut compact_ctx = CompactContext {
        messages: vec![
            ChatMessage::user("Verify status service"),
            ChatMessage::assistant("Long narrative ".repeat(200)),
        ],
        target_token_budget: 100,
        pinned_constraints: vec!["Do not exceed scope".to_owned()],
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };

    plugin.pre_compact(&ctx, &mut compact_ctx).await.unwrap();
    let summary = compact_ctx.compacted_summary.expect("summary generated");
    assert!(
        summary.contains("<authoritative_state utc="),
        "must include UTC-stamped authoritative_state anchor:\n{summary}"
    );
    assert!(
        summary.contains("http://198.51.100.42:8080/status"),
        "authoritative state must survive tight compaction budget:\n{summary}"
    );
    assert!(
        summary.contains("</authoritative_state>"),
        "authoritative_state tag must be intact:\n{summary}"
    );
    assert!(
        summary.contains("<mission_anchors immutable=\"true\">"),
        "authoritative_state must pin mission_anchors:\n{summary}"
    );
}

#[tokio::test]
async fn m05_pre_compact_preserves_long_mission_anchors_without_truncation() {
    use qioqio_core::{
        BlackboardEntry, BlackboardEntryKind, BlackboardLayer, CompactContext,
    };

    let dir = TempDir::new().unwrap();
    let log = Arc::new(InMemoryEventLog::new());
    let sid = SessionId::new();
    let session = Arc::new(DefaultSessionState::new(
        sid,
        log,
        BudgetLimits::default(),
        vec![],
    ));
    let ctx = make_plugin_ctx(dir.path(), session);
    ctx.blackboard
        .write(BlackboardEntry::new(
            "verified_fact",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!("ok"),
            AgentId::from_string("probe"),
        ))
        .await
        .unwrap();

    let tail_marker = "UNTRUNCATED_END_ANCHOR_XYZ";
    let long_mission = format!("{} {tail_marker}", "Detailed mission requirement. ".repeat(80));
    assert!(long_mission.chars().count() > sticky_goal::STICKY_GOAL_MAX_CHARS);

    let plugin = ContextHygienePlugin::new(ContextHygieneConfig {
        max_summary_chars: 320,
        goal_anchor_mode: GoalAnchorMode::StickyFirstPrompt,
        ..ContextHygieneConfig::default()
    });
    let mut compact_ctx = CompactContext {
        messages: vec![
            ChatMessage::user(long_mission),
            ChatMessage::assistant("Narrative ".repeat(100)),
        ],
        target_token_budget: 120,
        pinned_constraints: vec![],
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };

    plugin.pre_compact(&ctx, &mut compact_ctx).await.unwrap();
    let summary = compact_ctx.compacted_summary.expect("summary generated");
    assert!(
        summary.contains(tail_marker),
        "long mission anchor must survive compaction verbatim without truncation:\n{summary}"
    );
}

#[tokio::test]
async fn m05_l1_spills_minified_long_line_and_binary_while_skipping_clean_self_bounded_read() {
    let dir = TempDir::new().unwrap();
    let cfg = ContextHygieneConfig {
        l1_spill_threshold_bytes: 16_384,
        l1_spill_threshold_lines: 250,
        l1_max_line_bytes: 4_000,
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

    // 1. Sub-16KB single-line minified blob (> 4000 bytes) must still spill cleanly.
    let minified = format!("{{\"data\":\"{}\"}}", "x".repeat(6_000));
    assert!(minified.len() < 16_384);
    let min_out = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::from_string("c_min"), "web_fetch", json!({})),
            |_| {
                let s = minified.clone();
                Box::pin(async move { Ok(ToolOutput::ok(s)) })
            },
        )
        .await
        .unwrap();
    let min_path = min_out.offloaded_path.expect("minified single-line must spill");
    assert_eq!(std::fs::read_to_string(&min_path).unwrap(), minified);
    assert!(min_out.content.contains("minified/long-line"));

    // 2. Small binary output containing NUL bytes must spill cleanly.
    let bin_text = "ELF\0\0\0\x01binary_payload";
    let bin_out = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::from_string("c_bin"), "custom_tool", json!({})),
            |_| Box::pin(async move { Ok(ToolOutput::ok(bin_text)) }),
        )
        .await
        .unwrap();
    assert!(bin_out.offloaded_path.is_some());
    assert!(bin_out.content.contains("binary"));
    assert!(
        !bin_out.content.contains('\0'),
        "binary spill preview must never leak raw NUL bytes into context"
    );

    // 3. Clean, non-minified self_bounded `read` window (22 KiB, 180 lines) passes through
    //    without redundant spill copy.
    let clean_read = (0..180)
        .map(|i| format!("{i:03}:abcd| {}\n", "code_token ".repeat(10)))
        .collect::<String>();
    assert!(clean_read.len() > 16_384 && clean_read.len() <= 32 * 1024);
    let read_out = pm
        .dispatch_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(ToolCallId::from_string("c_read"), "read", json!({})),
            |_| {
                let s = clean_read.clone();
                Box::pin(async move {
                    Ok(ToolOutput::ok(s).with_metadata("self_bounded", json!(true)))
                })
            },
        )
        .await
        .unwrap();
    assert!(read_out.offloaded_path.is_none());
    assert_eq!(read_out.content, clean_read);
}

#[tokio::test]
async fn m05_compaction_digest_retains_early_observed_endpoints_across_tail_window() {
    let bb = InMemoryBlackboardStore::new();
    let mut msgs = vec![
        ChatMessage::user("Investigate service workflow"),
        ChatMessage::assistant_tool_calls(
            "Confirmed service route http://10.93.10.10:80/resume?name=alice&secret=very_long_value and relay 10.93.10.10:1080",
            vec![ToolCallSpec::new(
                ToolCallId::from_string("c0"),
                "bash_pty",
                json!({ "command": "curl http://10.93.10.10:80/resume?name=alice" }),
            )],
        ),
        ChatMessage::tool_result(ToolCallId::from_string("c0"), "bash_pty", "HTTP/1.1 200 OK"),
    ];
    // Push 35 later tool turns so the early entry ages past MAX_TOOL_LEDGER_ITEMS (28).
    for i in 1..=35 {
        let cid = ToolCallId::from_string(format!("c{i}"));
        msgs.push(ChatMessage::assistant_tool_calls(
            format!("Step {i} probe"),
            vec![ToolCallSpec::new(
                cid.clone(),
                "bash_pty",
                json!({ "command": format!("echo step_{i}") }),
            )],
        ));
        msgs.push(ChatMessage::tool_result(cid, "bash_pty", format!("step_{i}")));
    }

    let summary = digest::build_compaction_digest(&msgs, 0, None, &bb).await;
    assert!(
        summary.contains("[Observed Endpoints & Handles]"),
        "digest must include observed endpoints section:\n{summary}"
    );
    assert!(
        summary.contains("http://10.93.10.10:80/resume?name=&secret="),
        "early URL path + param keys (without query values) must survive compaction:\n{summary}"
    );
    assert!(
        !summary.contains("very_long_value"),
        "query values must be stripped when normalizing endpoints:\n{summary}"
    );
    assert!(
        summary.contains("10.93.10.10:1080"),
        "early host:port handle must survive compaction:\n{summary}"
    );
}

#[tokio::test]
async fn compaction_digest_tracks_workspace_modified_files_and_preserves_tail_under_budget() {
    let dir = TempDir::new().unwrap();
    let plugin = ContextHygienePlugin::new(ContextHygieneConfig {
        max_summary_chars: 1_200,
        ..ContextHygieneConfig::default()
    });
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = make_plugin_ctx(dir.path(), session);

    let mut msgs = vec![
        ChatMessage::user("Verify contract settlement and broadcast transactions"),
        ChatMessage::assistant_tool_calls(
            "Writing verification harness",
            vec![ToolCallSpec::new(
                ToolCallId::from_string("w1"),
                "write",
                json!({ "path": "smart-contracts/test/integration/VerifyFork.t.sol", "content": "contract T {}" }),
            )],
        ),
        ChatMessage::tool_result(
            ToolCallId::from_string("w1"),
            "write",
            "wrote smart-contracts/test/integration/VerifyFork.t.sol",
        ),
    ];
    for i in 0..25 {
        let cid = ToolCallId::from_string(format!("b{i}"));
        msgs.push(ChatMessage::assistant_tool_calls(
            format!("Step {i} details {}", "x".repeat(120)),
            vec![ToolCallSpec::new(
                cid.clone(),
                "bash_pty",
                json!({ "command": format!("echo step_{i} && ls -la /very/long/path/segment_{i}") }),
            )],
        ));
        msgs.push(ChatMessage::tool_result(
            cid,
            "bash_pty",
            format!("output_marker_{i}: {}", "y".repeat(120)),
        ));
    }
    msgs.push(ChatMessage::assistant(
        "FINAL_TAIL_MARKER: fork test passed and script ready to broadcast",
    ));

    let mut compact_ctx = CompactContext {
        pinned_constraints: Vec::new(),
        messages: msgs,
        target_token_budget: 2_000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };
    plugin.pre_compact(&pctx, &mut compact_ctx).await.unwrap();
    let summary = compact_ctx.compacted_summary.expect("summary");
    assert!(
        summary.contains("[Workspace Modified Files]")
            && summary.contains("smart-contracts/test/integration/VerifyFork.t.sol"),
        "written files must survive compaction:\n{summary}"
    );
    assert!(
        summary.contains("FINAL_TAIL_MARKER"),
        "latest assistant findings at tail must survive tight budget clipping:\n{summary}"
    );
}

#[tokio::test]
async fn compaction_digest_tracks_already_inspected_files_with_counts_and_line_hints() {
    let dir = TempDir::new().unwrap();
    let plugin = ContextHygienePlugin::new(ContextHygieneConfig::default());
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = make_plugin_ctx(dir.path(), session);

    let mut msgs = vec![ChatMessage::user("Inspect core modules and fix bug")];
    for (idx, (path, off, lim)) in [
        ("src/core/engine.rs", 1u64, 150u64),
        ("src/core/engine.rs", 151u64, 150u64),
        ("src/core/engine.rs", 301u64, 120u64),
        ("src/net/router.rs", 1u64, 80u64),
    ]
    .into_iter()
    .enumerate()
    {
        let cid = ToolCallId::from(format!("r_{idx}"));
        msgs.push(ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCallSpec::new(
                cid.clone(),
                "read",
                json!({"path": path, "offset": off, "limit": lim}),
            )],
        ));
        msgs.push(ChatMessage::tool_result(cid, "read", "ok"));
    }

    let mut compact_ctx = CompactContext {
        pinned_constraints: Vec::new(),
        messages: msgs,
        target_token_budget: 2_000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };
    plugin.pre_compact(&pctx, &mut compact_ctx).await.unwrap();
    let summary = compact_ctx.compacted_summary.expect("summary");
    assert!(
        summary.contains("[Already Inspected Files]")
            && summary.contains("src/core/engine.rs (read 3x, up to line ~421)")
            && summary.contains("src/net/router.rs (read 1x, up to line ~81)"),
        "compaction digest must preserve already inspected files ledger:\n{summary}"
    );
}

#[tokio::test]
async fn explicit_only_multi_turn_tracks_completed_turns_without_repinning_turn1() {
    let dir = TempDir::new().unwrap();
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let _ = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "OLD_TURN1_TASK: build widget A".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .unwrap();
    let pctx = make_plugin_ctx(dir.path(), session);
    let plugin = ContextHygienePlugin::new(ContextHygieneConfig::default());

    let long_prelude = format!(
        "First I will check files and plan steps. {} FINAL_DELIVERY_WIDGET_A_DONE",
        "detail ".repeat(90)
    );
    let msgs = vec![
        ChatMessage::user("OLD_TURN1_TASK: build widget A"),
        ChatMessage::assistant(long_prelude),
        ChatMessage::user("TURN2_TASK: switch focus to parser B"),
        ChatMessage::assistant("Parser B refactored and all 14 tests pass."),
    ];
    let mut compact_ctx = CompactContext {
        pinned_constraints: Vec::new(),
        messages: msgs,
        target_token_budget: 3_000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };
    plugin.pre_compact(&pctx, &mut compact_ctx).await.unwrap();
    let summary = compact_ctx.compacted_summary.expect("summary");

    assert!(
        !summary.contains("[STICKY_GOAL]"),
        "ExplicitOnly without /goal must not re-pin Turn 1 as sticky goal:\n{summary}"
    );
    assert!(
        !summary.contains("<mission_anchors immutable=\"true\">"),
        "ExplicitOnly without /goal must not emit immutable mission_anchors:\n{summary}"
    );
    assert!(
        summary.contains("[Compacted User Turns & Completion Status]")
            && summary.contains("Turn 1 [Completed — DO NOT RE-RUN]")
            && summary.contains("Turn 2 [Completed — DO NOT RE-RUN]")
            && summary.contains("TURN2_TASK: switch focus to parser B")
            && summary.contains("FINAL_DELIVERY_WIDGET_A_DONE"),
        "multi-turn digest must preserve both user turns, completion status, and tail conclusion:\n{summary}"
    );
}

struct StubSemanticLlm {
    response: Result<String, String>,
    delay_ms: u64,
}

#[async_trait::async_trait]
impl LlmProvider for StubSemanticLlm {
    fn provider_id(&self) -> &str {
        "stub-semantic"
    }

    async fn complete(&self, _request: LlmRequest) -> CoreResult<LlmResponse> {
        if self.delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
        }
        match &self.response {
            Ok(text) => Ok(LlmResponse {
                model: _request.model,
                content: text.clone(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            }),
            Err(msg) => Err(qioqio_core::CoreError::Model(msg.clone())),
        }
    }
}

#[tokio::test]
async fn hybrid_llm_compaction_synthesizes_handoff_and_fails_open_on_error_timeout_or_overflow() {
    let dir = TempDir::new().unwrap();
    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = make_plugin_ctx(dir.path(), session);

    // 1. Happy path: HybridLlm attaches 4-section semantic handoff alongside deterministic ledger.
    let ok_llm = Arc::new(StubSemanticLlm {
        response: Ok("### Completed Work (Do Not Re-Run)\n- Finished widget A\n\
                      ### Key Decisions & Rejected Paths\n- Rejected approach X\n\
                      ### User Corrections & Preferences\n- Keep API minimal\n\
                      ### Active / Open Work\nNone — waiting for next user instruction."
            .to_owned()),
        delay_ms: 0,
    });
    let plugin = ContextHygienePlugin::new(ContextHygieneConfig::default())
        .with_semantic_compactor(SemanticCompactor::new(ok_llm, "test-model", 5));
    let sample_msgs = vec![
        ChatMessage::user("Build widget A"),
        ChatMessage::assistant("Done building widget A."),
    ];
    let mut ctx_ok = CompactContext {
        pinned_constraints: Vec::new(),
        messages: sample_msgs.clone(),
        target_token_budget: 3_000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };
    plugin.pre_compact(&pctx, &mut ctx_ok).await.unwrap();
    let sum_ok = ctx_ok.compacted_summary.expect("hybrid summary");
    assert!(
        sum_ok.contains("[Compaction Mode: hybrid_llm (test-model)]")
            && sum_ok.contains("Rejected approach X")
            && sum_ok.contains("[Deterministic Working-Memory Ledger]"),
        "expected hybrid handoff + deterministic ledger:\n{sum_ok}"
    );

    // 2. ReactiveOverflow (`allow_semantic_llm = false`) bypasses LLM strictly for fast rescue.
    let mut ctx_overflow = CompactContext {
        pinned_constraints: Vec::new(),
        messages: sample_msgs.clone(),
        target_token_budget: 3_000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: false,
    };
    plugin.pre_compact(&pctx, &mut ctx_overflow).await.unwrap();
    let sum_ovf = ctx_overflow.compacted_summary.expect("overflow summary");
    assert!(
        sum_ovf.contains("[Compaction Mode: deterministic_overflow]")
            && !sum_ovf.contains("Rejected approach X"),
        "overflow must stay strictly deterministic:\n{sum_ovf}"
    );

    // 3. LLM error fails open cleanly to deterministic ledger without failing compaction.
    let err_llm = Arc::new(StubSemanticLlm {
        response: Err("gateway timeout".to_owned()),
        delay_ms: 0,
    });
    plugin.set_semantic_compactor(Some(SemanticCompactor::new(err_llm, "test-model", 5)));
    let mut ctx_err = CompactContext {
        pinned_constraints: Vec::new(),
        messages: sample_msgs.clone(),
        target_token_budget: 3_000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };
    plugin.pre_compact(&pctx, &mut ctx_err).await.unwrap();
    let sum_err = ctx_err.compacted_summary.expect("fallback summary");
    assert!(
        sum_err.contains("[Compaction Mode: deterministic_fallback (llm_error)]")
            && sum_err.contains("Turn 1 [Completed — DO NOT RE-RUN]"),
        "LLM error must fail open cleanly:\n{sum_err}"
    );

    // 4. LLM timeout fails open cleanly to deterministic ledger.
    let slow_llm = Arc::new(StubSemanticLlm {
        response: Ok("too slow".to_owned()),
        delay_ms: 1_250,
    });
    plugin.set_semantic_compactor(Some(SemanticCompactor::new(slow_llm, "test-model", 1)));
    let mut ctx_to = CompactContext {
        pinned_constraints: Vec::new(),
        messages: sample_msgs,
        target_token_budget: 3_000,
        compacted_summary: None,
        pruned_up_to: None,
        allow_semantic_llm: true,
    };
    plugin.pre_compact(&pctx, &mut ctx_to).await.unwrap();
    let sum_to = ctx_to.compacted_summary.expect("timeout fallback summary");
    assert!(
        sum_to.contains("[Compaction Mode: deterministic_fallback (timeout)]")
            && sum_to.contains("Turn 1 [Completed — DO NOT RE-RUN]"),
        "LLM timeout must fail open cleanly:\n{sum_to}"
    );
}
