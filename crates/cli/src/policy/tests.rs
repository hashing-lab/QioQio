use std::sync::atomic::{AtomicU64, Ordering};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use qioqio_core::{
    BlackboardStore, BudgetLimits, EventEnvelope, EventLog, EventPayload, ExecutorKind,
    HarnessPlugin, ModelHookContext, PluginContext, PluginManager, SessionId, SessionState,
    ToolCallId, ToolCallNext, ToolCallSpec, ToolContext, ToolOutput, ToolRegistry,
};
use qioqio_profiles::{ProfileConfig, TopologyKind};
use qioqio_tools::CodeModeConfig;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;

static POLICY_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct PolicyTempDir(PathBuf);

impl PolicyTempDir {
    fn new(prefix: &str) -> Self {
        let seq = POLICY_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_policy_test_{prefix}_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PolicyTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parse_policy_uri_or_path_handles_local_file_uris_and_rejects_remote_or_malformed() {
    assert_eq!(parse_policy_uri_or_path("file:///etc/passwd").unwrap(), "/etc/passwd");
    assert_eq!(
        parse_policy_uri_or_path("file://localhost/etc/passwd").unwrap(),
        "/etc/passwd"
    );
    assert_eq!(
        parse_policy_uri_or_path("FILE:///etc/passwd?foo=1#bar").unwrap(),
        "/etc/passwd"
    );
    assert_eq!(parse_policy_uri_or_path("file:/etc/passwd").unwrap(), "/etc/passwd");
    assert_eq!(
        parse_policy_uri_or_path("file:///%2e%2e/etc/passwd").unwrap(),
        "/../etc/passwd"
    );
    assert_eq!(parse_policy_uri_or_path("reports/ok.txt").unwrap(), "reports/ok.txt");

    assert!(parse_policy_uri_or_path("file://evil.com/etc/passwd").is_err());
    assert!(parse_policy_uri_or_path("file://localhost").is_err());
    assert!(parse_policy_uri_or_path("file:///%00/etc/passwd").is_err());
    assert!(parse_policy_uri_or_path("file:rel/path.txt").is_err());
    assert!(parse_policy_uri_or_path("").is_err());
}

#[test]
fn policy_path_within_writable_rejects_file_uri_escapes_and_symlinks() {
    let tmp = PolicyTempDir::new("writable");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::write(ws.join("reports/ok.txt"), "ok\n").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc", ws.join("dir_link_to_etc")).unwrap();
        std::os::unix::fs::symlink(
            "nonexistent_dir/../../outside_secret.txt",
            ws.join("sub/sym_tricky_dangling"),
        )
        .unwrap();
    }

    let canon_ws = std::fs::canonicalize(&ws).unwrap();
    let writable = vec![canon_ws.clone()];

    let ok_uri = format!("file://localhost{}/reports/ok.txt", canon_ws.display());
    assert!(policy_path_within_writable(&ok_uri, &canon_ws, &canon_ws, &writable));

    assert!(!policy_path_within_writable(
        "file:///tmp/pwned.txt",
        &canon_ws,
        &canon_ws,
        &writable
    ));
    assert!(!policy_path_within_writable(
        &format!("file://evil.com{}/reports/ok.txt", canon_ws.display()),
        &canon_ws,
        &canon_ws,
        &writable
    ));
    #[cfg(unix)]
    {
        assert!(!policy_path_within_writable(
            "dir_link_to_etc/cron.d/pwn",
            &canon_ws,
            &canon_ws,
            &writable
        ));
        assert!(!policy_path_within_writable(
            "sub/sym_tricky_dangling",
            &canon_ws,
            &canon_ws,
            &writable
        ));
    }
}

#[test]
fn extract_patch_target_paths_includes_move_to_headers() {
    let patch = "*** Begin Patch\n*** Update File: reports/ok.txt\n*** Move to: ../outside.txt\n*** End Patch\n";
    let targets = extract_patch_target_paths(patch, 1);
    assert_eq!(
        targets,
        vec!["reports/ok.txt".to_owned(), "../outside.txt".to_owned()]
    );
}

#[tokio::test]
async fn active_masks_does_not_leak_across_agents_in_same_session() {
    use qioqio_core::{AgentId, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog};
    use qioqio_profiles::{ExecutorKindTag, RoleBinding};

    let tmp = PolicyTempDir::new("mask_iso");
    let mut profile = ProfileConfig::default();
    profile.scenario.topology = TopologyKind::OrchestratorWorker;
    profile.roles.insert(
        "worker".to_owned(),
        RoleBinding {
            executor: ExecutorKindTag::Native,
            visible_tools: Some(vec!["read".to_owned(), "write".to_owned()]),
            ..RoleBinding::default()
        },
    );
    let plugin = RuntimePolicyPlugin::new(profile);
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::from_string("sess-iso"),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());

    let mut worker_meta = BTreeMap::new();
    worker_meta.insert("role".to_owned(), json!("worker"));
    let worker_pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: tmp.path().to_path_buf(),
        work_dir: tmp.path().to_path_buf(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&log),
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        metadata: worker_meta,
    };
    let mut messages = Vec::new();
    let mut mask = Some(["read".to_owned(), "write".to_owned()].into_iter().collect());
    let pinned = Vec::new();
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: "FROZEN",
        messages: &mut messages,
        tools: &[],
        visible_tool_mask: &mut mask,
        pinned_constraints: &pinned,
        role: "worker",
    };
    plugin.before_model(&worker_pctx, &mut mctx).await.unwrap();

    // Another agent in the same session without its own mask entry must NOT inherit worker's active_mask
    let mut other_meta = BTreeMap::new();
    other_meta.insert("role".to_owned(), json!("reviewer"));
    let other_pctx = PluginContext {
        agent_id: AgentId::from_string("other_agent"),
        metadata: other_meta,
        ..worker_pctx.clone()
    };
    let other_tctx = ToolContext::new(
        session.session_id().clone(),
        AgentId::from_string("other_agent"),
        tmp.path().to_path_buf(),
    );
    let out = plugin
        .wrap_tool_call(
            &other_pctx,
            &other_tctx,
            ToolCallSpec::new(ToolCallId::from_string("c1"), "audited_rg", json!({})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("allowed")) })),
        )
        .await
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(out.content, "allowed");

    // And a planner in the same session enforces its own role policy independently
    let mut planner_meta = BTreeMap::new();
    planner_meta.insert("role".to_owned(), json!("planner"));
    let planner_pctx = PluginContext {
        agent_id: AgentId::from_string("planner"),
        metadata: planner_meta,
        ..worker_pctx
    };
    let planner_tctx = ToolContext::new(
        session.session_id().clone(),
        AgentId::from_string("planner"),
        tmp.path().to_path_buf(),
    );
    let planner_out = plugin
        .wrap_tool_call(
            &planner_pctx,
            &planner_tctx,
            ToolCallSpec::new(ToolCallId::from_string("c2"), "write", json!({"path": "a.txt", "content": "x"})),
            ToolCallNext::new(|_| Box::pin(async { Ok(ToolOutput::ok("nope")) })),
        )
        .await
        .unwrap();
    assert!(planner_out.is_error);
    assert!(planner_out.content.contains("blocked for read-only planner"));
}

#[test]
fn resolve_plugin_context_does_not_leak_across_agents_in_same_session() {
    use qioqio_core::{AgentId, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog};

    let tmp = PolicyTempDir::new("ctx_iso");
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::from_string("sess-ctx"),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let bb: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let active_contexts: ActivePluginContexts = Arc::new(RwLock::new(BTreeMap::new()));

    let mut worker_meta = BTreeMap::new();
    worker_meta.insert("role".to_owned(), json!("worker"));
    let worker_ctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: tmp.path().to_path_buf(),
        work_dir: tmp.path().to_path_buf(),
        session: Arc::clone(&session),
        event_log: Arc::clone(&log),
        blackboard: Arc::clone(&bb),
        sandbox: None,
        sandbox_handle: None,
        metadata: worker_meta,
    };
    active_contexts
        .write()
        .unwrap()
        .insert((session.session_id().clone(), "worker".to_owned()), worker_ctx);

    let pm = Arc::new(PluginManager::new(1));
    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let cm = PolicyGuardedCodeModeTool::new(
        Arc::downgrade(&pm),
        reg,
        Arc::clone(&session),
        bb,
        active_contexts,
        "planner".to_owned(),
        CodeModeConfig::default(),
    );

    let other_tool_ctx = ToolContext::new(
        session.session_id().clone(),
        AgentId::from_string("other_agent"),
        tmp.path().to_path_buf(),
    );
    let resolved = cm.resolve_plugin_context(&other_tool_ctx);
    assert_eq!(resolved.agent_id, AgentId::from_string("other_agent"));
    assert_eq!(
        resolved.metadata.get("role").and_then(Value::as_str),
        Some("planner")
    );
}

#[tokio::test]
async fn event_enriching_session_observer_receives_redacted_persisted_envelope_and_ignores_dropped_rx() {
    use qioqio_core::{AgentId, DefaultSessionState, InMemoryEventLog};

    let mut profile = ProfileConfig::default();
    profile.plugins.config.m10_safety_guard.redact_secrets_in_output = true;

    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let inner: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::from_string("sess-obs"),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let session = EventEnrichingSession::new(
        inner,
        &profile,
        "worker",
        vec!["SuperSecretLiteral42".to_owned()],
    )
    .with_event_observer(tx);

    let id1 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "first prompt".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .expect("append first event");

    let id2 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelResponse {
                model: "mock".to_owned(),
                content: "leaked SuperSecretLiteral42".to_owned(),
                tool_calls: Vec::new(),
                usage: qioqio_core::TokenUsage::default(),
                finish_reason: qioqio_core::FinishReason::Stop,
                reasoning_content: None,
                opaque_state: None,
            },
        ))
        .await
        .expect("append second event");

    let ev1 = rx.recv().await.expect("observer receives event 1");
    assert_eq!(ev1.id, id1);
    assert_eq!(ev1.parent_id, None);

    let ev2 = rx.recv().await.expect("observer receives event 2");
    assert_eq!(ev2.id, id2);
    assert_eq!(ev2.parent_id, Some(id1));
    match ev2.payload {
        EventPayload::ModelResponse { content, .. } => {
            assert!(!content.contains("SuperSecretLiteral42"));
            assert!(content.contains("[REDACTED]"));
        }
        other => panic!("unexpected payload: {other:?}"),
    }

    // Drop receiver and verify append_event continues cleanly without error.
    drop(rx);
    let id3 = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::UserInput {
                content: "after drop".to_owned(),
                metadata: BTreeMap::new(),
            },
        ))
        .await
        .expect("append after receiver dropped must succeed");
    let persisted3 = log.get(&id3).await.expect("get event 3").expect("exists");
    assert_eq!(persisted3.parent_id, Some(id2));
}

#[tokio::test]
async fn event_enriching_session_turn_clock_overrides_and_resets_elapsed_secs() {
    use std::time::{Duration, Instant};
    use qioqio_core::{DefaultSessionState, InMemoryEventLog};

    let profile = ProfileConfig::default();
    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let inner: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::from_string("sess-clock"),
        log,
        BudgetLimits::default(),
        Vec::new(),
    ));
    let session = EventEnrichingSession::new(inner, &profile, "worker", Vec::new());

    // Simulate a turn clock anchored in the past (> 600s).
    if let Some(past) = Instant::now().checked_sub(Duration::from_secs(650)) {
        session.set_turn_clock(Some(past));
        let usage = session.budget_usage().await;
        assert!(
            usage.elapsed_secs >= 650,
            "expected elapsed_secs >= 650, got {}",
            usage.elapsed_secs
        );
    }

    // Resetting the turn clock at the start of a new turn clears elapsed_secs back to ~0.
    session.set_turn_clock(Some(Instant::now()));
    let usage_after_reset = session.budget_usage().await;
    assert!(
        usage_after_reset.elapsed_secs < 5,
        "expected reset elapsed_secs < 5, got {}",
        usage_after_reset.elapsed_secs
    );
}

#[tokio::test]
async fn runtime_policy_merges_interactive_terminal_rule_into_trailing_user_message() {
    use qioqio_core::{
        AgentId, ChatMessage, DefaultSessionState, InMemoryBlackboardStore, InMemoryEventLog, Role,
        ToolSpec,
    };

    let tmp = PolicyTempDir::new("mux_rule_merge");
    let profile = ProfileConfig::default();
    let reg = Arc::new(RwLock::new(ToolRegistry::new()));
    let mux_spec = ToolSpec {
        name: "mux_session".to_owned(),
        description: "interactive mux".to_owned(),
        parameters_schema: BTreeMap::new(),
        deferred: false,
        read_only: false,
        tags: Vec::new(),
    };
    struct DummyMuxTool(ToolSpec);
    #[async_trait::async_trait]
    impl qioqio_core::Tool for DummyMuxTool {
        fn spec(&self) -> ToolSpec {
            self.0.clone()
        }
        async fn execute(
            &self,
            _args: Value,
            _ctx: &ToolContext,
        ) -> qioqio_core::CoreResult<ToolOutput> {
            Ok(ToolOutput::ok("ok"))
        }
    }
    reg.write()
        .unwrap()
        .register_builtin(Arc::new(DummyMuxTool(mux_spec.clone())))
        .unwrap();

    let plan = Arc::new(crate::interactive::plan_lease::PlanModePlugin::new());
    let plugin = RuntimePolicyPlugin::new(profile)
        .with_hosted_tools(super::hosted_tools::HostedTools::new(&reg, plan));

    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let session: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::from_string("sess-mux-merge"),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let pctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("worker"),
        executor_kind: ExecutorKind::Native,
        workspace_root: tmp.path().to_path_buf(),
        work_dir: tmp.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: BTreeMap::new(),
    };

    let mut messages = vec![ChatMessage::user("user task")];
    let mut mask = None;
    let tools = vec![mux_spec];
    let mut mctx = ModelHookContext {
        step: 0,
        static_system_prefix: "FROZEN",
        messages: &mut messages,
        tools: &tools,
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx).await.unwrap();
    assert_eq!(
        messages.len(),
        2,
        "must emit append-only plugin_context message instead of mutating trailing Role::User in place"
    );
    assert_eq!(messages[0].role, Role::User);
    assert_eq!(messages[0].content, "user task");
    assert_eq!(messages[1].role, Role::User);
    assert_eq!(
        messages[1].plugin_context_source(),
        Some("plugin_context:cli_runtime_policy")
    );
    assert!(messages[1].content.contains(qioqio_tools::INTERACTIVE_TERMINAL_RULE));

    // Once persisted in earlier history, subsequent turns must NOT re-emit the terminal rule.
    messages[1].opaque_state = None;
    messages.push(ChatMessage::assistant("ack"));
    messages.push(ChatMessage::user("follow up"));
    let mut mctx_next = ModelHookContext {
        step: 1,
        static_system_prefix: "FROZEN",
        messages: &mut messages,
        tools: &tools,
        visible_tool_mask: &mut mask,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx_next).await.unwrap();
    assert_eq!(messages.len(), 4, "must not duplicate terminal rule once present in history");

    // When static_system_prefix already carries INTERACTIVE_TERMINAL_RULE, do not duplicate in messages.
    let mut messages2 = vec![ChatMessage::user("user task 2")];
    let mut mask2 = None;
    let prefix_with_rule = format!("FROZEN\n{}", qioqio_tools::INTERACTIVE_TERMINAL_RULE);
    let mut mctx2 = ModelHookContext {
        step: 1,
        static_system_prefix: &prefix_with_rule,
        messages: &mut messages2,
        tools: &tools,
        visible_tool_mask: &mut mask2,
        pinned_constraints: &[],
        role: "worker",
    };
    plugin.before_model(&pctx, &mut mctx2).await.unwrap();
    assert_eq!(messages2.len(), 1);
    assert!(!messages2[0].content.contains(qioqio_tools::INTERACTIVE_TERMINAL_RULE));
}

#[tokio::test]
async fn explicit_role_reasoning_effort_overrides_m09_sandwich_on_wire_and_telemetry() {
    use qioqio_core::{
        AgentId, ChatMessage, DefaultSessionState, FinishReason, InMemoryBlackboardStore,
        InMemoryEventLog, LlmRequest, LlmResponse, ModelCallNext, ReasoningEffort, TokenUsage,
    };

    let tmp = PolicyTempDir::new("role_effort_override");
    let mut profile = ProfileConfig::default();
    profile.model.reasoning_sandwich.enabled = true;
    profile.model.reasoning_sandwich.planning = ReasoningEffort::High;
    profile.model.reasoning_sandwich.execution = ReasoningEffort::Medium;
    profile.roles.insert(
        "planner".to_owned(),
        qioqio_profiles::RoleBinding {
            reasoning_effort: Some(ReasoningEffort::Low),
            ..Default::default()
        },
    );

    let log: Arc<dyn EventLog> = Arc::new(InMemoryEventLog::new());
    let inner: Arc<dyn SessionState> = Arc::new(DefaultSessionState::new(
        SessionId::from_string("sess-role-effort"),
        Arc::clone(&log),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let session = Arc::new(EventEnrichingSession::new(
        inner,
        &profile,
        "planner",
        Vec::new(),
    ));

    // 1. Telemetry resolves explicit planner role effort (`Low`) ahead of enabled sandwich (`High`).
    let planner_ev_id = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("planner"),
            ExecutorKind::Native,
            EventPayload::ModelRequest {
                model: "deepseek-flash".to_owned(),
                static_prefix_hash: "prefix-hash".to_owned(),
                message_count: 1,
                visible_tools: Vec::new(),
                reasoning_effort: None,
            },
        ))
        .await
        .expect("append planner ModelRequest");
    let planner_ev = log.get(&planner_ev_id).await.unwrap().unwrap();
    match planner_ev.payload {
        EventPayload::ModelRequest {
            reasoning_effort, ..
        } => assert_eq!(reasoning_effort, Some(ReasoningEffort::Low)),
        other => panic!("unexpected payload: {other:?}"),
    }

    // Non-overridden role (`worker`) still inherits enabled sandwich execution effort (`Medium`).
    session.set_current_role("worker");
    let worker_ev_id = session
        .append_event(EventEnvelope::new(
            None,
            AgentId::from_string("worker"),
            ExecutorKind::Native,
            EventPayload::ModelRequest {
                model: "deepseek-flash".to_owned(),
                static_prefix_hash: "prefix-hash".to_owned(),
                message_count: 1,
                visible_tools: Vec::new(),
                reasoning_effort: None,
            },
        ))
        .await
        .expect("append worker ModelRequest");
    let worker_ev = log.get(&worker_ev_id).await.unwrap().unwrap();
    match worker_ev.payload {
        EventPayload::ModelRequest {
            reasoning_effort, ..
        } => assert_eq!(reasoning_effort, Some(ReasoningEffort::Medium)),
        other => panic!("unexpected payload: {other:?}"),
    }

    // 2. RuntimePolicyPlugin::wrap_model_call overrides pre-stamped M09 stage effort (`High` -> `Low`)
    //    for roles with an explicit `reasoning_effort`, while leaving non-overridden roles intact.
    let plugin = RuntimePolicyPlugin::new(profile);
    let mut planner_meta = BTreeMap::new();
    planner_meta.insert("role".to_owned(), json!("planner"));
    let planner_ctx = PluginContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("planner"),
        executor_kind: ExecutorKind::Native,
        workspace_root: tmp.path().to_path_buf(),
        work_dir: tmp.path().to_path_buf(),
        session: session.clone(),
        event_log: Arc::clone(&log),
        blackboard: Arc::new(InMemoryBlackboardStore::new()),
        sandbox: None,
        sandbox_handle: None,
        metadata: planner_meta,
    };

    let req = LlmRequest {
        model: "deepseek-flash".to_owned(),
        static_system_prefix: "FROZEN".to_owned(),
        messages: vec![ChatMessage::user("dispatch")],
        tools: Vec::new(),
        visible_tool_mask: None,
        temperature: None,
        max_tokens: None,
        reasoning_effort: Some(ReasoningEffort::High), // Simulates M09 stamping WorkflowStage::Plan
        cache_hint: None,
        timeout_ms: None,
    };
    let seen_planner = Arc::new(RwLock::new(None));
    let seen_cl = Arc::clone(&seen_planner);
    let _ = plugin
        .wrap_model_call(
            &planner_ctx,
            req.clone(),
            ModelCallNext::new(move |r: LlmRequest| {
                let seen_cl = Arc::clone(&seen_cl);
                Box::pin(async move {
                    *seen_cl.write().unwrap() = r.reasoning_effort;
                    Ok(LlmResponse {
                        content: "ok".to_owned(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                        finish_reason: FinishReason::Stop,
                        model: r.model,
                        opaque_state: None,
                    })
                })
            }),
        )
        .await
        .unwrap();
    assert_eq!(*seen_planner.read().unwrap(), Some(ReasoningEffort::Low));

    // Non-overridden role (`worker`) keeps M09's stamped reasoning effort intact.
    let mut worker_meta = BTreeMap::new();
    worker_meta.insert("role".to_owned(), json!("worker"));
    let worker_ctx = PluginContext {
        metadata: worker_meta,
        agent_id: AgentId::from_string("worker"),
        ..planner_ctx
    };
    let seen_worker = Arc::new(RwLock::new(None));
    let seen_w_cl = Arc::clone(&seen_worker);
    let _ = plugin
        .wrap_model_call(
            &worker_ctx,
            req,
            ModelCallNext::new(move |r: LlmRequest| {
                let seen_w_cl = Arc::clone(&seen_w_cl);
                Box::pin(async move {
                    *seen_w_cl.write().unwrap() = r.reasoning_effort;
                    Ok(LlmResponse {
                        content: "ok".to_owned(),
                        reasoning_content: None,
                        tool_calls: Vec::new(),
                        usage: TokenUsage::default(),
                        finish_reason: FinishReason::Stop,
                        model: r.model,
                        opaque_state: None,
                    })
                })
            }),
        )
        .await
        .unwrap();
    assert_eq!(*seen_worker.read().unwrap(), Some(ReasoningEffort::High));
}
