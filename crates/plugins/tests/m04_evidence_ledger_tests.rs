use std::collections::BTreeMap;
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};

use async_trait::async_trait;
use qioqio_core::{
    AgentId, AgentTask, BlackboardStore, BudgetLimits, CoreError, CoreResult, DefaultSessionState,
    EventEnvelope, EventLog, EventPayload, ExecutionContext, ExecutorKind, FinishReason,
    HarnessEngine, InMemoryBlackboardStore, InMemoryEventLog, LlmProvider, LlmRequest, LlmResponse,
    PluginManager, SessionId, SessionState, TaskId, TokenUsage, ToolCallId, ToolCallSpec,
    ToolOutput, ToolRegistry,
};
use qioqio_plugins::{
    AttemptStatus, AttemptWriteRequest, BlackboardLedgerOptions, BlackboardPluginConfig,
    DeliverableStatus, DeliverableWriteRequest, EvidenceGrade, InputScope, SqliteWalStore,
    StateBlackboardPlugin, VerifierCommand, build_blackboard_snapshot, export_dag_html,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

async fn append_tool_pair(
    log: &InMemoryEventLog,
    call_id: &str,
    tool_name: &str,
    command: &str,
    exit_code: Option<i32>,
    is_error: bool,
    timed_out: bool,
) -> String {
    let cid = ToolCallId::from_string(call_id);
    log.append(EventEnvelope::new(
        None,
        AgentId::from_string("a1"),
        ExecutorKind::Native,
        EventPayload::ToolCall {
            call_id: cid.clone(),
            tool_name: tool_name.to_owned(),
            arguments: json!({"command": command}),
        },
    ))
    .await
    .unwrap();

    let mut out = if is_error {
        ToolOutput::err("command failed")
    } else {
        ToolOutput::ok("command output")
    };
    if let Some(code) = exit_code {
        out = out.with_metadata("exit_code", json!(code));
    }
    if timed_out {
        out = out.with_metadata("timed_out", json!(true));
    }

    let eid = log
        .append(EventEnvelope::new(
            None,
            AgentId::from_string("a1"),
            ExecutorKind::Native,
            EventPayload::ToolResult {
                call_id: cid,
                tool_name: tool_name.to_owned(),
                output: out,
                duration_ms: 12,
            },
        ))
        .await
        .unwrap();
    eid.to_string()
}

#[tokio::test]
async fn m04_three_grades_dedup_auto_downgrade_and_reopen_candidate() {
    let dir = TempDir::new().unwrap();
    let store: Arc<dyn BlackboardStore> =
        Arc::new(SqliteWalStore::open(dir.path().join("ledger.db")).unwrap());
    let log = Arc::new(InMemoryEventLog::new());
    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store));
    let agent = AgentId::from_string("hunter-1");

    // 1. Missing evidence_event_id is rejected
    let missing_res = plugin
        .record_attempt(
            store.as_ref(),
            log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "auth-login".to_owned(),
                vector: "sqli".to_owned(),
                input_scope: InputScope::from_items(&["' OR 1=1--"], "small sqli list"),
                requested_grade: EvidenceGrade::ScopedTried,
                evidence_event_id: "non-existent-event".to_owned(),
                from_facts: Vec::new(),
                note: None,
                author: agent.clone(),
            },
        )
        .await;
    assert!(matches!(missing_res, Err(CoreError::NotFound(_))));

    // 2. Timed-out / non-zero exit event auto-downgrades HardClosed/ScopedTried -> EnvError
    let err_ev = append_tool_pair(
        &log,
        "call-timeout",
        "bash_pty",
        "curl -s https://target/login </script>",
        Some(124),
        true,
        true,
    )
    .await;
    let downgraded = plugin
        .record_attempt(
            store.as_ref(),
            log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "auth-login".to_owned(),
                vector: "sqli".to_owned(),
                input_scope: InputScope::from_items(&["' OR 1=1--"], "small sqli list"),
                requested_grade: EvidenceGrade::HardClosed,
                evidence_event_id: err_ev.clone(),
                from_facts: vec!["fact/endpoint".to_owned()],
                note: Some("gateway timed out".to_owned()),
                author: agent.clone(),
            },
        )
        .await
        .unwrap();
    assert!(downgraded.recorded);
    assert!(downgraded.downgraded_to_env_error);
    assert_eq!(downgraded.record.grade, EvidenceGrade::EnvError);
    assert_eq!(downgraded.record.exit_code, Some(124));
    assert!(
        downgraded
            .record
            .command_snapshot
            .as_deref()
            .unwrap()
            .contains("curl -s")
    );

    // 3. EnvError does NOT block subsequent ScopedTried on same (target, vector, scope)
    let ok_ev1 = append_tool_pair(
        &log,
        "call-ok-1",
        "bash_pty",
        "sqlmap --batch --level=1",
        Some(0),
        false,
        false,
    )
    .await;
    let scope_a = InputScope::from_items(&["' OR 1=1--", "admin'--"], "basic list (2)");
    let scoped_1 = plugin
        .record_attempt(
            store.as_ref(),
            log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "auth-login".to_owned(),
                vector: "sqli".to_owned(),
                input_scope: scope_a.clone(),
                requested_grade: EvidenceGrade::ScopedTried,
                evidence_event_id: ok_ev1,
                from_facts: vec!["fact/endpoint".to_owned()],
                note: Some("no hit in basic list".to_owned()),
                author: agent.clone(),
            },
        )
        .await
        .unwrap();
    assert!(scoped_1.recorded);
    assert!(!scoped_1.downgraded_to_env_error);
    assert_eq!(scoped_1.record.grade, EvidenceGrade::ScopedTried);
    assert_eq!(scoped_1.record.exit_code, Some(0));

    // 4. ScopedTried blocks identical (target, vector, input_scope.hash)
    let ok_ev2 = append_tool_pair(
        &log,
        "call-ok-2",
        "bash_pty",
        "sqlmap --batch --level=1",
        Some(0),
        false,
        false,
    )
    .await;
    let dup_scoped = plugin
        .record_attempt(
            store.as_ref(),
            log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "auth-login".to_owned(),
                vector: "sqli".to_owned(),
                input_scope: scope_a.clone(),
                requested_grade: EvidenceGrade::ScopedTried,
                evidence_event_id: ok_ev2.clone(),
                from_facts: Vec::new(),
                note: None,
                author: agent.clone(),
            },
        )
        .await
        .unwrap();
    assert!(!dup_scoped.recorded);
    assert!(dup_scoped.deduplicated_or_blocked);

    // 5. ScopedTried ALLOWS different input_scope.hash on same (target, vector)
    let scope_b = InputScope::from_items(&["SLEEP(5)", "1' AND 1=1--", "UNION SELECT 1"], "time+union");
    let diff_scope = plugin
        .record_attempt(
            store.as_ref(),
            log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "auth-login".to_owned(),
                vector: "sqli".to_owned(),
                input_scope: scope_b.clone(),
                requested_grade: EvidenceGrade::ScopedTried,
                evidence_event_id: ok_ev2,
                from_facts: Vec::new(),
                note: None,
                author: agent.clone(),
            },
        )
        .await
        .unwrap();
    assert!(diff_scope.recorded);
    assert!(!diff_scope.deduplicated_or_blocked);

    // 6. HardClosed blocks (target, vector) regardless of input_scope
    let ok_ev3 = append_tool_pair(
        &log,
        "call-ok-3",
        "bash_pty",
        "check_prepared_statements",
        Some(0),
        false,
        false,
    )
    .await;
    let hard = plugin
        .record_attempt(
            store.as_ref(),
            log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "users-api".to_owned(),
                vector: "ssti".to_owned(),
                input_scope: InputScope::from_items(&["static"], "static template check"),
                requested_grade: EvidenceGrade::HardClosed,
                evidence_event_id: ok_ev3.clone(),
                from_facts: Vec::new(),
                note: Some("pure JSON serializer, no template engine".to_owned()),
                author: agent.clone(),
            },
        )
        .await
        .unwrap();
    assert!(hard.recorded);
    let hard_blocked = plugin
        .record_attempt(
            store.as_ref(),
            log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "users-api".to_owned(),
                vector: "ssti".to_owned(),
                input_scope: InputScope::from_items(&["{{7*7}}"], "different scope"),
                requested_grade: EvidenceGrade::ScopedTried,
                evidence_event_id: ok_ev3,
                from_facts: Vec::new(),
                note: None,
                author: agent.clone(),
            },
        )
        .await
        .unwrap();
    assert!(!hard_blocked.recorded);
    assert!(hard_blocked.deduplicated_or_blocked);

    // 7. Writing a new Fact for target marks ScopedTried as ReopenCandidate, leaving HardClosed untouched
    let fact_out = plugin
        .record_fact(
            store.as_ref(),
            "fact/waf-bypass-header",
            Some("auth-login"),
            json!({"info": "X-Forwarded-For bypasses WAF"}),
            vec!["fact/endpoint".to_owned()],
            agent.clone(),
        )
        .await
        .unwrap();
    assert_eq!(fact_out.reopened_attempt_ids.len(), 2);

    // Same scope_a is now allowed again!
    let ok_ev4 = append_tool_pair(
        &log,
        "call-ok-4",
        "bash_pty",
        "sqlmap -H 'X-Forwarded-For: 127.0.0.1'",
        Some(0),
        false,
        false,
    )
    .await;
    let reopened_retry = plugin
        .record_attempt(
            store.as_ref(),
            log.as_ref(),
            AttemptWriteRequest {
                id: None,
                target: "auth-login".to_owned(),
                vector: "sqli".to_owned(),
                input_scope: scope_a,
                requested_grade: EvidenceGrade::ScopedTried,
                evidence_event_id: ok_ev4,
                from_facts: vec!["fact/waf-bypass-header".to_owned()],
                note: None,
                author: agent.clone(),
            },
        )
        .await
        .unwrap();
    assert!(reopened_retry.recorded);

    // HardClosed on users-api remains HardClosed even if a fact is written for users-api
    let users_fact = plugin
        .record_fact(
            store.as_ref(),
            "fact/users-extra",
            Some("users-api"),
            json!({"info": "new header"}),
            Vec::new(),
            agent,
        )
        .await
        .unwrap();
    assert!(users_fact.reopened_attempt_ids.is_empty());

    let board = build_blackboard_snapshot(store.as_ref()).await.unwrap();
    assert!(
        board
            .attempts
            .iter()
            .filter(|a| a.status == AttemptStatus::ReopenCandidate)
            .count()
            == 2
    );
}

#[tokio::test]
async fn m04_deliverable_record_before_report_m07_cancel_and_dag_html_export() {
    let dir = TempDir::new().unwrap();
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let cancel_token = CancellationToken::new();
    let (watch_tx, watch_rx) = watch::channel(false);

    let plugin = StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store))
        .with_verified_deliverable_cancel_token(cancel_token.clone())
        .with_verified_deliverable_watch(watch_tx);
    let agent = AgentId::from_string("exploiter");

    // Seed facts and >35 entries to verify top_k=10_000 does not truncate at 32
    plugin
        .record_fact(
            store.as_ref(),
            "fact/root",
            Some("web-app"),
            json!({"url": "http://localhost:8080</script><script>alert(1)</script>"}),
            Vec::new(),
            agent.clone(),
        )
        .await
        .unwrap();

    for i in 0..36 {
        let eid = append_tool_pair(
            &log,
            &format!("bulk-call-{i}"),
            "bash_pty",
            &format!("probe --id={i}"),
            Some(0),
            false,
            false,
        )
        .await;
        let out = plugin
            .record_attempt(
                store.as_ref(),
                log.as_ref(),
                AttemptWriteRequest {
                    id: None,
                    target: format!("bulk-target-{i}"),
                    vector: "xss".to_owned(),
                    input_scope: InputScope::from_items(&[&format!("p{i}")], "bulk"),
                    requested_grade: EvidenceGrade::ScopedTried,
                    evidence_event_id: eid,
                    from_facts: vec!["fact/root".to_owned()],
                    note: None,
                    author: agent.clone(),
                },
            )
            .await
            .unwrap();
        assert!(out.recorded);
    }

    // Idempotent Record-Before-Report
    let (rec1, dedup1) = plugin
        .record_deliverable(
            store.as_ref(),
            DeliverableWriteRequest {
                id: None,
                name: "final-flag".to_owned(),
                kind: "flag".to_owned(),
                value: "FLAG{m04_dag_ok}".to_owned(),
                evidence_event_id: None,
                from_facts: vec!["fact/root".to_owned()],
                author: agent.clone(),
            },
        )
        .await
        .unwrap();
    assert!(!dedup1);
    assert_eq!(rec1.status, DeliverableStatus::Pending);

    let (rec2, dedup2) = plugin
        .record_deliverable(
            store.as_ref(),
            DeliverableWriteRequest {
                id: None,
                name: "final-flag".to_owned(),
                kind: "flag".to_owned(),
                value: "FLAG{m04_dag_ok}".to_owned(),
                evidence_event_id: None,
                from_facts: vec!["fact/root".to_owned()],
                author: agent,
            },
        )
        .await
        .unwrap();
    assert!(dedup2);
    assert_eq!(rec1.id, rec2.id);
    assert!(!cancel_token.is_cancelled());
    assert!(!*watch_rx.borrow());

    // M07 command verification triggers CancellationToken + watch::Sender<bool>
    let cmd = VerifierCommand::new("echo_flag_check", "echo", vec!["verified".to_owned()]);
    let verified = plugin
        .verify_deliverable_with_command(
            store.as_ref(),
            &rec1.id,
            &cmd,
            dir.path(),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(verified.status, DeliverableStatus::Verified);
    assert!(cancel_token.is_cancelled());
    assert!(*watch_rx.borrow());

    // Snapshot has all 36 attempts + fact + deliverable (no 32-entry truncation)
    let board = plugin.snapshot(store.as_ref()).await.unwrap();
    assert_eq!(board.attempts.len(), 36);
    assert_eq!(board.deliverables.len(), 1);
    assert!(
        board
            .edges
            .iter()
            .any(|e| e.from == "fact/root" && e.to == rec1.id && e.relation == "supports")
    );

    // Single-file dark interactive HTML export: zero external URLs, XSS-safe
    let html = export_dag_html(&board);
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(!html.contains("<script src"));
    assert!(!html.contains("<link rel=\"stylesheet\""));
    assert!(!html.contains("https://"));
    assert!(!html.contains("http://localhost:8080</script>"));
    assert!(html.contains("\\u003c/script\\u003e"));
    assert!(html.contains("FLAG{m04_dag_ok}"));
}

struct HookLedgerLlm {
    ev_id: String,
    calls: StdMutex<usize>,
}

#[async_trait]
impl LlmProvider for HookLedgerLlm {
    fn provider_id(&self) -> &str {
        "hook-ledger-mock"
    }

    async fn complete(&self, request: LlmRequest) -> CoreResult<LlmResponse> {
        let mut g = self.calls.lock().unwrap();
        *g += 1;
        if *g == 1 {
            Ok(LlmResponse {
                model: request.model,
                content: "recording attempt and fact via bb_write".to_owned(),
                reasoning_content: None,
                tool_calls: vec![
                    ToolCallSpec::new(
                        ToolCallId::from_string("tc-att"),
                        "bb_write",
                        json!({
                            "key": "evidence/attempt/hook-1",
                            "record_type": "attempt",
                            "target": "api-v2",
                            "vector": "idor",
                            "grade": "hard_closed",
                            "evidence_event_id": self.ev_id,
                            "input_scope": {"count": 1, "hash": "h1", "summary": "id=2"},
                            "from_facts": ["fact/init"]
                        }),
                    ),
                    ToolCallSpec::new(
                        ToolCallId::from_string("tc-fact"),
                        "bb_write",
                        json!({
                            "key": "fact/init",
                            "layer": "core",
                            "kind": "fact",
                            "target": "api-v2",
                            "value": {"note": "discovered /v2/users"}
                        }),
                    ),
                ],
                usage: TokenUsage::default(),
                finish_reason: FinishReason::ToolCalls,
                opaque_state: None,
            })
        } else {
            Ok(LlmResponse {
                model: request.model,
                content: "completed".to_owned(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
                finish_reason: FinishReason::Stop,
                opaque_state: None,
            })
        }
    }
}

#[tokio::test]
async fn m04_wrap_tool_call_enforces_attempt_downgrade_on_bb_write() {
    let dir = TempDir::new().unwrap();
    let store: Arc<dyn BlackboardStore> = Arc::new(InMemoryBlackboardStore::new());
    let log = Arc::new(InMemoryEventLog::new());
    let fail_ev = append_tool_pair(
        &log,
        "pre-call",
        "bash_pty",
        "curl /v2/users",
        Some(1),
        true,
        false,
    )
    .await;

    let plugin = Arc::new(
        StateBlackboardPlugin::new(BlackboardPluginConfig::default(), Arc::clone(&store))
            .with_ledger_options(BlackboardLedgerOptions::default()),
    );
    let mut reg = ToolRegistry::new();
    let pm = Arc::new(PluginManager::new(2));
    pm.mount(plugin, &mut reg).unwrap();

    let llm = Arc::new(HookLedgerLlm {
        ev_id: fail_ev,
        calls: StdMutex::new(0),
    });
    let engine = HarnessEngine::with_default_dispatcher(llm, pm, Arc::new(StdRwLock::new(reg)));
    let session = Arc::new(DefaultSessionState::new(
        SessionId::new(),
        log.clone(),
        BudgetLimits::default(),
        Vec::new(),
    ));
    let ctx = ExecutionContext {
        session_id: session.session_id().clone(),
        agent_id: AgentId::from_string("agent-hook"),
        workspace_root: dir.path().to_path_buf(),
        work_dir: dir.path().to_path_buf(),
        session,
        event_log: log,
        blackboard: Arc::clone(&store),
        sandbox: None,
        sandbox_handle: None,
        plugin_manager: None,
        tool_registry: None,
        blackboard_path: None,
        env: BTreeMap::new(),
        cancel_rx: None,
    };

    let outcome = engine
        .run(
            AgentTask {
                task_id: TaskId::new(),
                prompt: "Write ledger via bb_write".to_owned(),
                role: "worker".to_owned(),
                static_system_prefix: "STATIC".to_owned(),
                model: "mock".to_owned(),
                budget: BudgetLimits::default(),
                metadata: BTreeMap::new(),
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(outcome.verified);

    let board = build_blackboard_snapshot(store.as_ref()).await.unwrap();
    assert_eq!(board.attempts.len(), 1);
    assert_eq!(board.attempts[0].grade, EvidenceGrade::EnvError);
    assert_eq!(board.attempts[0].exit_code, Some(1));
}
