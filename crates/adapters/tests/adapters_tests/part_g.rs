//! Task C1 — Real ACP Interop & Bootstrap Readiness regression tests.
//!
//! Covers the three-stage delegation loop (`delegate -> fail -> retry -> pass`)
//! against `tests/fixtures/mock_acp_agent.py` for both the one-shot executor
//! and the persistent Zed-style session worker, plus capability-negotiation
//! event recording and cancel/self-heal recovery.

use super::*;

fn mock_acp_fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("mock_acp_agent.py")
}

fn mock_acp_config(id: &str, extra_args: &[&str]) -> AcpAgentAdapterConfig {
    let mut args = vec![
        mock_acp_fixture().to_str().unwrap().to_owned(),
        "--mode".to_owned(),
        "echo".to_owned(),
    ];
    args.extend(extra_args.iter().map(|a| (*a).to_owned()));
    AcpAgentAdapterConfig::new(id, "mock-acp", "python3")
        .with_args(args)
        .with_auto_inject_blackboard_mcp(false)
        .with_permission_policy(AcpPermissionPolicy::ApproveSafeOnly)
}

async fn capability_events(log: &Arc<InMemoryEventLog>) -> Vec<Value> {
    log.all_events()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ExternalAgentOutput { stream, content, .. } if stream == "capability" => {
                serde_json::from_str(content.as_str()).ok()
            }
            _ => None,
        })
        .collect()
}

/// Stage-by-stage regression for the classic delegation loop:
/// 1. delegate -> the external agent fails the turn (JSON-RPC error),
/// 2. the harness session records the failure,
/// 3. a retry on the same adapter succeeds.
#[tokio::test]
async fn acp_delegation_three_stage_fail_retry_pass() {
    let tmp = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (ev_log, session, ctx) = make_ctx(tmp.path(), None, bb, None);
    let adapter = AcpAgentAdapter::new(mock_acp_config("acp-3stage", &[]));

    // Stage 1: delegate — the external agent reports an internal error.
    let err = adapter
        .execute(
            make_task("[mode:error] fix the failing build", BudgetLimits::default()),
            &ctx,
        )
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("ACP prompt failed"), "msg={msg}");
    assert!(msg.contains("Simulated internal ACP agent error"), "msg={msg}");
    assert_eq!(session.status().await, SessionStatus::Failed);

    // Stage 2: retry the delegation — same adapter, corrected turn.
    let out = adapter
        .execute(
            make_task("[mode:echo] retry the fix", BudgetLimits::default()),
            &ctx,
        )
        .await
        .expect("retry delegation must pass after the failed turn");
    assert!(out.final_output.contains("echo: "), "out={}", out.final_output);
    assert!(out.verified, "retry turn must be verified");
    assert_eq!(out.termination, RunTermination::Completed);
    assert_eq!(session.status().await, SessionStatus::Completed);

    // Capability negotiation must be recorded per connection: protocol
    // version, agent identity, and capability flags land in the event log.
    let caps = capability_events(&ev_log).await;
    assert_eq!(caps.len(), 2, "one capability record per execute");
    for cap in &caps {
        assert_eq!(cap["protocolVersion"], 1, "cap={cap}");
        assert_eq!(cap["agentInfo"]["name"], "mock-acp-agent", "cap={cap}");
        assert_eq!(cap["agentCapabilities"]["loadSession"], false, "cap={cap}");
    }
}

/// The persistent worker keeps ONE subprocess and ONE ACP `sessionId` across
/// `execute()` calls: the mock's per-session prompt counter must climb while
/// the session count stays flat, and the capability record is emitted exactly
/// once per spawned worker.
#[tokio::test]
async fn acp_persistent_session_reuses_subprocess_and_session() {
    let tmp = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (ev_log, _session, ctx) = make_ctx(tmp.path(), None, bb, None);
    let adapter = AcpAgentAdapter::new(mock_acp_config("acp-persist", &[]).with_persistent_session(true));

    let parse_session_echo = |out: &str| -> Value {
        let parsed: Value = serde_json::from_str(out.trim()).unwrap_or(Value::Null);
        assert!(parsed.is_object(), "out={out}");
        parsed
    };

    let turn1 = adapter
        .execute(make_task("[mode:session_echo] turn one", BudgetLimits::default()), &ctx)
        .await
        .unwrap();
    let s1 = parse_session_echo(&turn1.final_output);
    assert_eq!(s1["mode"], "session_echo");
    assert_eq!(s1["sessionPrompts"], 1, "s1={s1}");
    assert_eq!(s1["totalSessions"], 1, "s1={s1}");
    let session_id = s1["sessionId"].as_str().unwrap().to_owned();

    let turn2 = adapter
        .execute(make_task("[mode:session_echo] turn two", BudgetLimits::default()), &ctx)
        .await
        .unwrap();
    let s2 = parse_session_echo(&turn2.final_output);
    assert_eq!(s2["sessionId"].as_str().unwrap(), session_id, "s2={s2}");
    assert_eq!(s2["sessionPrompts"], 2, "s2={s2}");
    assert_eq!(s2["totalSessions"], 1, "s2={s2}: session must be reused, not cold-started");

    // One capability record for the whole worker lifetime (single initialize).
    let caps = capability_events(&ev_log).await;
    assert_eq!(caps.len(), 1, "caps={caps:?}");
    assert_eq!(caps[0]["agentInfo"]["name"], "mock-acp-agent");
}

/// Three-stage delegation loop on the persistent worker: a failed turn must
/// NOT tear down the live session; the retry passes on the SAME session.
#[tokio::test]
async fn acp_persistent_three_stage_fail_retry_pass_preserves_session() {
    let tmp = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev_log, _session, ctx) = make_ctx(tmp.path(), None, bb, None);
    let adapter = AcpAgentAdapter::new(mock_acp_config("acp-persist-3stage", &[]).with_persistent_session(true));

    async fn run(
        adapter: &AcpAgentAdapter,
        ctx: &ExecutionContext,
        prompt: String,
    ) -> Result<qioqio_core::AgentRunOutcome, CoreError> {
        adapter
            .execute(make_task(prompt, BudgetLimits::default()), ctx)
            .await
    }

    // Stage 1: successful delegation establishes the live session.
    let turn1 = run(&adapter, &ctx, "[mode:session_echo] establish session".to_owned()).await.unwrap();
    let s1: Value = serde_json::from_str(turn1.final_output.trim()).unwrap();
    assert_eq!(s1["sessionPrompts"], 1, "s1={s1}");
    let session_id = s1["sessionId"].as_str().unwrap().to_owned();

    // Stage 2: the agent fails the turn — error surfaces, worker survives.
    let err = run(&adapter, &ctx, "[mode:error] broken turn".to_owned()).await.unwrap_err();
    assert!(err.to_string().contains("ACP prompt failed"), "err={err}");

    // Stage 3: retry passes on the same session (prompt counter continues).
    let turn3 = run(&adapter, &ctx, "[mode:session_echo] retry after failure".to_owned()).await.unwrap();
    let s3: Value = serde_json::from_str(turn3.final_output.trim()).unwrap();
    assert_eq!(s3["sessionId"].as_str().unwrap(), session_id, "s3={s3}");
    assert_eq!(s3["sessionPrompts"], 3, "s3={s3}: failed turn still consumed a prompt slot");
    assert_eq!(s3["totalSessions"], 1, "s3={s3}");
}

/// Cancelling an in-flight persistent turn and immediately delegating again
/// must self-heal: the follow-up turn completes (either on the surviving
/// worker or a freshly respawned one).
#[tokio::test]
async fn acp_persistent_cancel_then_delegate_self_heals() {
    let tmp = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev_log, _session, ctx) = make_ctx(tmp.path(), None, bb, None);
    let adapter = Arc::new(AcpAgentAdapter::new(
        mock_acp_config("acp-persist-cancel", &[]).with_persistent_session(true),
    ));

    let slow_task = make_task(
        "[mode:cancel_slow] [wait_secs:6] long running turn",
        BudgetLimits::default(),
    );
    let slow_task_id = slow_task.task_id.clone();
    let adapter_for_turn = Arc::clone(&adapter);
    let ctx_for_turn = make_ctx(tmp.path(), None, Arc::new(InMemoryBlackboardStore::new()), None).2;
    let in_flight = tokio::spawn(async move {
        adapter_for_turn
            .execute(slow_task, &ctx_for_turn)
            .await
            .map(|_| ())
    });

    // Let the turn reach session/prompt, then cancel through the public API.
    tokio::time::sleep(Duration::from_millis(600)).await;
    adapter.cancel(&slow_task_id).await.unwrap();
    let cancelled = tokio::time::timeout(Duration::from_secs(5), in_flight)
        .await
        .expect("cancelled turn must settle")
        .unwrap();
    assert!(cancelled.is_err(), "cancelled turn must surface an error");

    // Follow-up delegation self-heals on a (re)spawned persistent worker.
    let follow = adapter
        .execute(
            make_task("[mode:session_echo] follow-up after cancel", BudgetLimits::default()),
            &ctx,
        )
        .await
        .expect("follow-up delegation after cancel must pass");
    let sf: Value = serde_json::from_str(follow.final_output.trim()).unwrap();
    assert_eq!(sf["mode"], "session_echo");
    assert_eq!(sf["totalSessions"], 1, "sf={sf}");
}

/// The capability snapshot must whitelist agent-declared metadata only:
/// authMethod `env`/`args`/`_meta` (which can carry launch secrets) are
/// stripped even when the agent includes them.
#[test]
fn capability_snapshot_strips_auth_launch_details() {
    let init_json = json!({
        "protocolVersion": 1,
        "agentCapabilities": { "loadSession": true, "promptCapabilities": {} },
        "authMethods": [{
            "id": "pi_terminal_login",
            "name": "Launch pi in the terminal",
            "type": "terminal",
            "env": { "PI_API_KEY": "sk-secret" },
            "args": ["--terminal-login"],
            "_meta": { "terminal-auth": { "command": "/usr/bin/node", "args": ["/pi/index.js"] } }
        }],
        "agentInfo": { "name": "pi-acp", "version": "9.9.9" }
    });
    let init_resp: agent_client_protocol::v1::schema::InitializeResponse =
        serde_json::from_value(init_json).expect("valid InitializeResponse");
    let snapshot = qioqio_adapters::test_support::capability_snapshot_for_test(&init_resp, None);
    let rendered = snapshot.to_string();
    assert_eq!(snapshot["agentInfo"]["name"], "pi-acp");
    assert_eq!(snapshot["agentCapabilities"]["loadSession"], true);
    let method = &snapshot["authMethods"][0];
    assert_eq!(method["id"], "pi_terminal_login");
    assert_eq!(method["type"], "terminal");
    assert!(method.get("env").is_none(), "env must be stripped: {method}");
    assert!(method.get("args").is_none(), "args must be stripped: {method}");
    assert!(method.get("_meta").is_none(), "_meta must be stripped: {method}");
    assert!(!rendered.contains("sk-secret"), "rendered={rendered}");
}

/// M11 ACP hard-steering invariant: per-task metadata `persistent_session = true` +
/// `disable_mcp_injection = true` activates persistent session reuse even when the adapter
/// defaults to one-shot AND strictly suppresses MCP server injection even when configured.
#[tokio::test]
async fn acp_per_task_persistent_and_disable_mcp_reuses_session_without_mcp() {
    let tmp = TempDir::new().unwrap();
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev_log, _session, mut ctx) = make_ctx(tmp.path(), None, bb, None);
    ctx.blackboard_path = Some(tmp.path().join("bb.jsonl"));
    ctx.env
        .insert(qioqio_adapters::ENV_DISABLE_MCP_INJECTION.to_owned(), "1".to_owned());

    let cfg = mock_acp_config("acp-hard-steer-nomcp", &[])
        .with_persistent_session(false)
        .with_auto_inject_blackboard_mcp(true)
        .with_mcp_server(qioqio_adapters::AcpMcpServerSpec::new(
            "forbidden-mcp",
            "/nonexistent/should-never-be-injected",
        ));
    let adapter = AcpAgentAdapter::new(cfg);

    let mut t1 = make_task("[mode:session_echo] turn one", BudgetLimits::default());
    t1.metadata.insert("persistent_session".to_owned(), json!(true));
    t1.metadata.insert("disable_mcp_injection".to_owned(), json!(true));
    let out1 = adapter.execute(t1, &ctx).await.expect("turn 1 must pass without MCP");
    let s1: Value = serde_json::from_str(out1.final_output.trim()).unwrap();
    assert_eq!(s1["sessionPrompts"], 1, "s1={s1}");
    assert_eq!(s1["totalSessions"], 1, "s1={s1}");
    let session_id = s1["sessionId"].as_str().unwrap().to_owned();

    let mut t2 = make_task("[mode:session_echo] steered turn two", BudgetLimits::default());
    t2.metadata.insert("persistent_session".to_owned(), json!(true));
    t2.metadata.insert("disable_mcp_injection".to_owned(), json!(true));
    let out2 = adapter.execute(t2, &ctx).await.expect("turn 2 must reuse persistent session");
    let s2: Value = serde_json::from_str(out2.final_output.trim()).unwrap();
    assert_eq!(s2["sessionId"].as_str().unwrap(), session_id, "s2={s2}");
    assert_eq!(s2["sessionPrompts"], 2, "s2={s2}");
    assert_eq!(s2["totalSessions"], 1, "s2={s2}");
}
