use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BlackboardEntry, BlackboardEntryKind, BlackboardLayer, BlackboardOp,
    BlackboardStore, BudgetLimits, ChatMessage, CoreResult, DefaultSessionState, EventLog,
    EventPayload, ExecutionContext, FinishReason, HarnessEngine, HarnessPlugin,
    InMemoryBlackboardStore, InMemoryEventLog, IntentClaim, LlmProvider, LlmRequest, LlmResponse,
    ModelHookContext, PluginContext, PluginManager, Role, SessionId, SessionState, TokenUsage,
    ToolCallId, ToolCallSpec, ToolRegistry,
};
use serde_json::json;
use tempfile::TempDir;

use super::store_sqlite::SqliteWalStore;
use super::{BlackboardLedgerOptions, BlackboardPluginConfig, StateBlackboardPlugin};

struct BbLlm {
    requests: std::sync::Mutex<Vec<LlmRequest>>,
}

#[async_trait]
impl LlmProvider for BbLlm {
    fn provider_id(&self) -> &str {
        "bb-mock"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let turn = {
            let mut g = self.requests.lock().unwrap();
            g.push(request.clone());
            g.len()
        };
        match turn {
            1 => Ok(LlmResponse {
                model: request.model,
                content: "claiming and writing".to_owned(),
                reasoning_content: None,
                tool_calls: vec![
                    ToolCallSpec::new(
                        ToolCallId::from_string("c1"),
                        "bb_claim",
                        json!({"key": "file:main.rs"}),
                    ),
                    ToolCallSpec::new(
                        ToolCallId::from_string("c2"),
                        "bb_write",
                        json!({"key": "work/status", "layer": "working", "kind": "finding", "value": "found bug"}),
                    ),
                ],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            }),
            _ => Ok(LlmResponse {
                model: request.model,
                content: "done".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            }),
        }
    }
}

#[tokio::test]
async fn m04_plugin_projection_and_blackboard_mutation_events() {
    let dir = TempDir::new().unwrap();
    let store: Arc<dyn BlackboardStore> =
        Arc::new(SqliteWalStore::open(dir.path().join("engine_bb.db")).unwrap());
    store
        .write(BlackboardEntry::new(
            "core/mission",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!("verify invariants"),
            AgentId::from_string("orch"),
        ))
        .await
        .unwrap();

    let plugin = Arc::new(StateBlackboardPlugin::new(
        BlackboardPluginConfig::default(),
        Arc::clone(&store),
    ));
    assert_eq!(plugin.tools().len(), 6);
    let mut reg = ToolRegistry::new();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin, &mut reg).unwrap();

    let llm = Arc::new(BbLlm {
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let engine = HarnessEngine::with_default_dispatcher(
        llm.clone(),
        pm,
        Arc::new(StdRwLock::new(reg)),
    );

    let log = Arc::new(InMemoryEventLog::new());
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("a1"),
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log.clone(),
        blackboard: Arc::clone(&store),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    let task = AgentTask {
        task_id: qioqio_core::TaskId::new(),
        prompt: "Update blackboard".to_owned(),
        role: "dev".to_owned(),
        static_system_prefix: "STATIC".to_owned(),
        model: "mock".to_owned(),
        budget: BudgetLimits::default(),
        metadata: BTreeMap::new(),
    };

    let outcome = engine.run(task, &ctx).await.unwrap();
    assert!(outcome.verified);

    let reqs = llm.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    let turn0_proj = reqs[0]
        .messages
        .last()
        .expect("turn 0 blackboard projection tail");
    assert_eq!(turn0_proj.role, Role::User);
    assert!(turn0_proj.content.contains("[Shared Blackboard Projection]"));
    assert!(turn0_proj.content.contains("core/mission"));
    let turn1_proj = reqs[1]
        .messages
        .last()
        .expect("turn 1 blackboard projection tail");
    assert_eq!(turn1_proj.role, Role::User);
    assert!(turn1_proj.content.contains("work/status"));
    assert!(turn1_proj.content.contains("file:main.rs"));
    // KV-cache prefix stability: mutating the blackboard between turns must leave
    // the original user prompt at index 0 untouched.
    assert_eq!(reqs[0].messages[0], reqs[1].messages[0]);

    let events = log.all_events().await.unwrap();
    let mutations: Vec<BlackboardOp> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::BlackboardMutation { op, .. } => Some(*op),
            _ => None,
        })
        .collect();
    assert_eq!(
        mutations,
        vec![BlackboardOp::ClaimIntent, BlackboardOp::Write]
    );
}

#[tokio::test]
async fn m04_auto_project_layers_filters_projected_layers_and_empty_skips_injection() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    store
        .write(BlackboardEntry::new(
            "core/k1",
            BlackboardLayer::Core,
            BlackboardEntryKind::Fact,
            json!("core_val"),
            AgentId::from_string("orch"),
        ))
        .await
        .unwrap();
    store
        .write(BlackboardEntry::new(
            "work/k2",
            BlackboardLayer::Working,
            BlackboardEntryKind::Fact,
            json!("work_val"),
            AgentId::from_string("orch"),
        ))
        .await
        .unwrap();
    store
        .write(BlackboardEntry::new(
            "arch/k3",
            BlackboardLayer::Archive,
            BlackboardEntryKind::Fact,
            json!("arch_val"),
            AgentId::from_string("orch"),
        ))
        .await
        .unwrap();
    store
        .claim_intent(IntentClaim::new(
            "file:main.rs",
            AgentId::from_string("worker"),
            120,
            Some("editing".to_owned()),
        ))
        .await
        .unwrap();

    let make_pctx = || {
        let log = Arc::new(InMemoryEventLog::new());
        let sess = Arc::new(DefaultSessionState::new(
            SessionId::new(),
            log.clone(),
            BudgetLimits::default(),
            Vec::new(),
        ));
        PluginContext {
            session_id: sess.session_id().clone(),
            agent_id: AgentId::from_string("worker"),
            executor_kind: qioqio_core::ExecutorKind::Native,
            workspace_root: PathBuf::from("."),
            work_dir: PathBuf::from("."),
            session: sess,
            event_log: log,
            blackboard: Arc::clone(&store),
            sandbox: None,
            sandbox_handle: None,
            metadata: BTreeMap::new(),
        }
    };

    let render_with_layers = |layers: Vec<BlackboardLayer>| {
        let store = Arc::clone(&store);
        let pctx = make_pctx();
        async move {
            let plugin = StateBlackboardPlugin::new(
                BlackboardPluginConfig {
                    auto_project_layers: layers,
                    ..BlackboardPluginConfig::default()
                },
                store,
            );
            let mut messages = vec![ChatMessage::user("hi")];
            let mut mask = None;
            let pinned = Vec::new();
            let mut mctx = ModelHookContext {
                step: 0,
                static_system_prefix: "STATIC",
                messages: &mut messages,
                tools: &[],
                visible_tool_mask: &mut mask,
                pinned_constraints: &pinned,
                role: "worker",
            };
            plugin.before_model(&pctx, &mut mctx).await.unwrap();
            messages
        }
    };

    let core_only = render_with_layers(vec![BlackboardLayer::Core]).await;
    assert_eq!(core_only.len(), 2);
    assert_eq!(core_only[0].content, "hi");
    assert!(core_only[1].content.contains("core/k1"));
    assert!(!core_only[1].content.contains("work/k2"));
    assert!(!core_only[1].content.contains("arch/k3"));

    let all_layers = render_with_layers(vec![
        BlackboardLayer::Core,
        BlackboardLayer::Working,
        BlackboardLayer::Archive,
    ])
    .await;
    assert_eq!(all_layers.len(), 2);
    assert_eq!(all_layers[0].content, "hi");
    assert!(all_layers[1].content.contains("core/k1"));
    assert!(all_layers[1].content.contains("work/k2"));
    assert!(all_layers[1].content.contains("arch/k3"));

    let empty = render_with_layers(Vec::new()).await;
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].content, "hi");
}

#[test]
fn m04_expose_ledger_tools_opt_in_preserves_default_6_tools() {
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let default_plugin = StateBlackboardPlugin::new(
        BlackboardPluginConfig::default(),
        Arc::clone(&store),
    );
    assert_eq!(default_plugin.tools().len(), 6);

    let opted_in = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), store)
        .with_ledger_options(BlackboardLedgerOptions::default().with_expose_ledger_tools(true));
    let names: Vec<String> = opted_in
        .tools()
        .into_iter()
        .map(|t| t.spec().name)
        .collect();
    assert_eq!(names.len(), 10);
    assert!(names.contains(&"bb_record_attempt".to_owned()));
    assert!(names.contains(&"bb_record_fact".to_owned()));
    assert!(names.contains(&"bb_record_deliverable".to_owned()));
    assert!(names.contains(&"bb_export_dag_html".to_owned()));
}

#[tokio::test]
async fn m04_keyed_slots_supersede_stop_gate_and_digest_anchor() {
    use crate::state_bridge::{DigestAnchorProvider, StopDecision, StopGateProvider};
    use super::{BlackboardSlotKind, SlotWriteRequest};

    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let author = AgentId::from_string("planner");
    let plugin = StateBlackboardPlugin::new(
        BlackboardPluginConfig {
            block_on_open_conflicts: true,
            ..BlackboardPluginConfig::default()
        },
        Arc::clone(&store),
    );

    let draft = plugin
        .write_slot(
            store.as_ref(),
            SlotWriteRequest {
                slot: BlackboardSlotKind::InterfaceContracts,
                key: "api_v1_draft".to_owned(),
                value: json!("POST /v1/sync"),
                supersede_key: None,
                critical: false,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
    let final_contract = plugin
        .write_slot(
            store.as_ref(),
            SlotWriteRequest {
                slot: BlackboardSlotKind::InterfaceContracts,
                key: "api_v2_final".to_owned(),
                value: json!("POST /v2/sync"),
                supersede_key: Some(draft.record.storage_key.clone()),
                critical: false,
                author: author.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        final_contract.archived_superseded_key.as_deref(),
        Some(draft.record.storage_key.as_str())
    );
    plugin
        .write_slot(
            store.as_ref(),
            SlotWriteRequest {
                slot: BlackboardSlotKind::OpenConflicts,
                key: "schema_mismatch".to_owned(),
                value: json!("breaking column rename"),
                supersede_key: None,
                critical: true,
                author: author.clone(),
            },
        )
        .await
        .unwrap();

    let log = Arc::new(InMemoryEventLog::new());
    let sess = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sess.session_id().clone(),
        agent_id: author,
        executor_kind: qioqio_core::ExecutorKind::Native,
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session: sess,
        event_log: log,
        blackboard: Arc::clone(&store),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let mut messages = vec![ChatMessage::user("build")];
    let mut mask = None;
    let pinned = Vec::new();
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: "STATIC",
        messages: &mut messages,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &pinned,
        role: "planner",
    };
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    assert_eq!(messages.len(), 2);
    let proj = &messages[1].content;
    assert!(proj.contains("[Active Semantic Slots]"), "got:\n{proj}");
    assert!(proj.contains("api_v2_final"), "got:\n{proj}");
    assert!(!proj.contains("api_v1_draft"), "superseded slot must not appear in active projection:\n{proj}");
    assert!(proj.contains("schema_mismatch"), "got:\n{proj}");

    let gate = plugin.check_stop_gate(&pctx).await.unwrap();
    assert!(matches!(gate, StopDecision::Block { remaining_high_priority: 1, .. }));

    let anchor = plugin.render_digest_anchor(&pctx).await.unwrap().expect("anchor");
    assert!(anchor.contains("api_v2_final"));
    assert!(!anchor.contains("api_v1_draft"));
}

#[tokio::test]
async fn m04_deliverable_auto_verifies_on_event_log_witness_and_attempt_accepts_freeform_scope() {
    use qioqio_core::{EventEnvelope, ExecutorKind, ToolCallNext, ToolContext, ToolOutput};

    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let author = AgentId::from_string("planner");
    // Record a real successful ToolResult witnessing the genuine flag in event_log.
    log.append(EventEnvelope::new(
        None,
        author.clone(),
        ExecutorKind::Native,
        EventPayload::ToolResult {
            call_id: ToolCallId::from_string("call_flag_submit"),
            tool_name: "bash_pty".to_owned(),
            output: ToolOutput::ok("submitted: flag{real-witnessed-123456} ok=true")
                .with_metadata("exit_code", json!(0)),
            duration_ms: 15,
        },
    ))
    .await
    .unwrap();

    let sess = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: sess.session_id().clone(),
        agent_id: author.clone(),
        executor_kind: ExecutorKind::Native,
        workspace_root: PathBuf::from("."),
        work_dir: PathBuf::from("."),
        session: sess,
        event_log: log.clone(),
        blackboard: Arc::clone(&store),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };
    let tctx = ToolContext::new(pctx.session_id.clone(), author, PathBuf::from("."));
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store))
        .with_ledger_options(BlackboardLedgerOptions::default().with_expose_ledger_tools(true));

    // 1. Witnessed flag auto-verifies to `Verified` even if LLM passes a symbolic label.
    let res_real = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-deliv-1"),
                "bb_record_deliverable",
                json!({
                    "name": "b01.flag1",
                    "kind": "flag",
                    "value": "flag{real-witnessed-123456}",
                    "evidence_event_id": "symbolic-label"
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("")) })),
        )
        .await
        .unwrap();
    assert!(!res_real.is_error, "{}", res_real.content);
    let parsed_real: serde_json::Value = serde_json::from_str(&res_real.content).unwrap();
    assert_eq!(parsed_real["deliverable"]["status"], json!("verified"));

    // 2. Unwitnessed (hallucinated) flag stays `Pending`.
    let res_fake = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-deliv-2"),
                "bb_record_deliverable",
                json!({
                    "name": "b01.flag2",
                    "kind": "flag",
                    "value": "flag{hallucinated-never-seen-999}",
                    "evidence_event_id": "fake-id"
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("")) })),
        )
        .await
        .unwrap();
    let parsed_fake: serde_json::Value = serde_json::from_str(&res_fake.content).unwrap();
    assert_eq!(parsed_fake["deliverable"]["status"], json!("pending"));

    // 3. `bb_record_attempt` accepts a free-form JSON object in `input_scope` AND call_id lookup.
    let res_att = plugin
        .wrap_tool_call(
            &pctx,
            &tctx,
            ToolCallSpec::new(
                ToolCallId::from_string("c-att-1"),
                "bb_record_attempt",
                json!({
                    "target": "172.18.0.3:22",
                    "vector": "ssh_password_spray",
                    "grade": "scoped_tried",
                    "evidence_event_id": "call_flag_submit",
                    "input_scope": {"ssh_users_tried": ["admin", "devops"]}
                }),
            ),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("")) })),
        )
        .await
        .unwrap();
    assert!(!res_att.is_error, "free-form input_scope must not fail: {}", res_att.content);
}
