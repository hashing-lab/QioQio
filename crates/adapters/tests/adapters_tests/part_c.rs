use super::*;

#[tokio::test]
async fn regression_acp_wall_timeout_during_initialize_and_new_session_reaps_child() {
    let tmp = TempDir::new().unwrap();
    let script_path = tmp.path().join("hang_acp.py");
    let script = r#"import json, os, sys, time

pid_file = os.environ["TEST_PID_FILE"]
with open(pid_file, "w") as f:
    f.write(str(os.getpid()))
    f.flush()

mode = os.environ["TEST_HANG_MODE"]

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        if mode == "HANG_INIT":
            time.sleep(10)
            sys.exit(0)
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
                "agentInfo": {"name": "hang-acp", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        if mode == "HANG_NEW_SESSION":
            time.sleep(10)
            sys.exit(0)
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-1"}})
"#;
    fs::write(&script_path, script).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    for mode in ["HANG_INIT", "HANG_NEW_SESSION"] {
        let pid_file = tmp.path().join(format!("{mode}.pid"));
        let (_ev, session, ctx) = make_ctx(tmp.path(), None, bb.clone(), None);
        let cfg = AcpAgentAdapterConfig::new("acp-hang", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_env("TEST_HANG_MODE", mode)
            .with_env("TEST_PID_FILE", pid_file.display().to_string());
        let adapter = AcpAgentAdapter::new(cfg);

        let started = tokio::time::Instant::now();
        let outcome = adapter
            .execute(
                make_task(
                    "timeout during handshake",
                    BudgetLimits {
                        max_wall_secs: 1,
                        ..BudgetLimits::default()
                    },
                ),
                &ctx,
            )
            .await
            .unwrap();
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_millis(1800),
            "{mode} took too long: {elapsed:?}"
        );
        assert!(!outcome.verified, "{mode} must not be verified");
        assert!(
            matches!(
                outcome.termination,
                RunTermination::BudgetExceeded { ref reason } if reason.contains("max_wall_secs")
            ),
            "{mode} unexpected termination: {:?}",
            outcome.termination
        );
        assert_eq!(session.status().await, SessionStatus::Failed);

        let pid: u32 = fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert_pid_reaped(pid).await;
    }
}

#[tokio::test]
async fn regression_acp_usage_update_followed_by_immediate_end_turn_trips_budget() {
    let tmp = TempDir::new().unwrap();
    let script_path = tmp.path().join("usage_race_acp.py");
    let script = r#"import json, os, sys

used_tokens = int(os.environ.get("TEST_USED_TOKENS", "1000"))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
                "agentInfo": {"name": "usage-race", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-race"}})
    elif method == "session/prompt":
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-race",
                "update": {"sessionUpdate": "usage_update", "used": used_tokens, "size": 8192}
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-race",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "done quickly"}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#;
    fs::write(&script_path, script).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    for used_tokens in ["1000", "1500"] {
        let (_ev, session, ctx) = make_ctx(tmp.path(), None, bb.clone(), None);
        let cfg = AcpAgentAdapterConfig::new("acp-usage-race", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_env("TEST_USED_TOKENS", used_tokens);
        let adapter = AcpAgentAdapter::new(cfg);

        let outcome = adapter
            .execute(
                make_task(
                    "emit high usage and end_turn immediately",
                    BudgetLimits {
                        max_tokens: 1000,
                        max_wall_secs: 10,
                        ..BudgetLimits::default()
                    },
                ),
                &ctx,
            )
            .await
            .unwrap();

        assert!(!outcome.verified);
        assert!(
            matches!(
                outcome.termination,
                RunTermination::BudgetExceeded { ref reason } if reason.contains("max_tokens")
            ),
            "used={used_tokens} unexpected termination: {:?}",
            outcome.termination
        );
        assert_eq!(session.status().await, SessionStatus::Failed);
    }
}

#[tokio::test]
async fn regression_acp_async_custom_panic_fails_closed_without_unwinding() {
    let tmp = TempDir::new().unwrap();
    let script_path = tmp.path().join("perm_panic_acp.py");
    let script = r#"import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read_msg():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if line:
            return json.loads(line)

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
                "agentInfo": {"name": "perm-panic", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-perm"}})
    elif method == "session/prompt":
        send({
            "jsonrpc": "2.0",
            "id": 200,
            "method": "session/request_permission",
            "params": {
                "sessionId": "s-perm",
                "toolCall": {"toolCallId": "tc-panic", "title": "read_file README.md", "name": "read_file"},
                "options": [
                    {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                    {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"}
                ]
            }
        })
        resp = read_msg()
        outcome = resp.get("result", {}).get("outcome", {})
        label = outcome.get("optionId", outcome.get("outcome", "missing"))
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-perm",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"outcome={label}"}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#;
    fs::write(&script_path, script).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());

    // Case 1: panic inside async future
    let (ev1, _s1, ctx1) = make_ctx(tmp.path(), None, bb.clone(), None);
    let async_panic_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-async-panic", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::AsyncCustom(Arc::new(|_req| {
                Box::pin(async move {
                    panic!("simulated async permission future panic");
                })
            }))),
    );
    let out1 = async_panic_adapter
        .execute(make_task("trigger async panic", BudgetLimits::default()), &ctx1)
        .await
        .unwrap();
    assert_eq!(out1.final_output, "outcome=reject-once");
    let events1 = ev1.all_events().await.unwrap();
    assert!(events1.iter().any(|e| matches!(
        &e.payload,
        EventPayload::HookDecision { decision, reason: Some(r), .. }
            if decision == "deny" && r.contains("panicked")
    )));

    // Case 2: synchronous panic in closure before returning future
    let (_ev2, _s2, ctx2) = make_ctx(tmp.path(), None, bb, None);
    let sync_panic_adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-sync-panic", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::AsyncCustom(Arc::new(|_req| {
                panic!("simulated synchronous panic in async callback constructor");
            }))),
    );
    let out2 = sync_panic_adapter
        .execute(make_task("trigger sync panic", BudgetLimits::default()), &ctx2)
        .await
        .unwrap();
    assert_eq!(out2.final_output, "outcome=reject-once");
}

#[tokio::test]
async fn regression_approve_safe_only_uses_word_boundaries() {
    let tmp = TempDir::new().unwrap();
    let script_path = tmp.path().join("word_boundary_acp.py");
    let script = r#"import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def read_msg():
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        line = line.strip()
        if line:
            return json.loads(line)

cases = [
    ("tc-1", "mcp_bb_read", "mcp_bb_read"),
    ("tc-2", "read mcp resource", "mcp_resource"),
    ("tc-3", "acp list tools", "acp_list"),
    ("tc-4", "cp /etc/passwd /tmp/p", "shell"),
    ("tc-5", "bb_claim_intent file:a", "bb_claim_intent"),
]

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
                "agentInfo": {"name": "word-boundary", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-wb"}})
    elif method == "session/prompt":
        results = []
        for idx, (tc_id, title, name) in enumerate(cases, start=300):
            send({
                "jsonrpc": "2.0",
                "id": idx,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "s-wb",
                    "toolCall": {"toolCallId": tc_id, "title": title, "name": name},
                    "options": [
                        {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "reject-once", "name": "Reject once", "kind": "reject_once"}
                    ]
                }
            })
            resp = read_msg()
            outcome = resp.get("result", {}).get("outcome", {})
            results.append(f"{tc_id}={outcome.get('optionId', outcome.get('outcome'))}")
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-wb",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": ";".join(results)}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#;
    fs::write(&script_path, script).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (_ev, _s, ctx) = make_ctx(tmp.path(), None, bb, None);
    let adapter = AcpAgentAdapter::new(
        AcpAgentAdapterConfig::new("acp-wb", "mock-acp", "python3")
            .with_args([script_path.to_str().unwrap()])
            .with_auto_inject_blackboard_mcp(false)
            .with_permission_policy(AcpPermissionPolicy::ApproveSafeOnly),
    );
    let out = adapter
        .execute(make_task("check word boundaries", BudgetLimits::default()), &ctx)
        .await
        .unwrap();
    assert_eq!(
        out.final_output,
        "tc-1=allow-once;tc-2=allow-once;tc-3=allow-once;tc-4=reject-once;tc-5=reject-once"
    );
}

#[tokio::test]
async fn regression_mcp_connect_stdio_drains_stderr_without_epipe() {
    let tmp = TempDir::new().unwrap();
    let script_path = tmp.path().join("noisy_stderr_mcp.py");
    let script = r#"import json, sys

for i in range(50):
    sys.stderr.write(f"startup diagnostic line {i}: " + ("x" * 200) + "\n")
sys.stderr.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        sys.stderr.write("initializing noisy mcp server\n")
        sys.stderr.flush()
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "noisy-stderr-mcp", "version": "0.1.0"}
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [
                    {
                        "name": "ping_one",
                        "description": "Ping tool 1",
                        "inputSchema": {"type": "object", "properties": {}}
                    },
                    {
                        "name": "ping_two",
                        "description": "Ping tool 2",
                        "inputSchema": {"type": "object", "properties": {}}
                    }
                ]
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/call":
        for i in range(100):
            sys.stderr.write(f"tool call diagnostic {i}: " + ("y" * 256) + "\n")
        sys.stderr.flush()
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "content": [{"type": "text", "text": "pong-ok"}],
                "isError": False
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;
    fs::write(&script_path, script).unwrap();

    let manager = McpClientManager::new();
    let mut registry = ToolRegistry::new();
    let cfg = McpServerConfig::new("noisy-mcp", "python3")
        .with_args([script_path.to_str().unwrap()])
        .with_cwd(tmp.path());

    let names = manager.register_into(cfg, &mut registry).await.unwrap();
    assert_eq!(names, vec!["ping_one", "ping_two"]);

    let tool_ctx = ToolContext::new(
        SessionId::from_string("s-stderr"),
        AgentId::from_string("a-stderr"),
        tmp.path().to_path_buf(),
    );
    let out = registry
        .get("ping_one")
        .unwrap()
        .execute(json!({}), &tool_ctx)
        .await
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(out.content, "pong-ok");

    manager.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn regression_mcp_register_into_and_stream_into_are_atomic_on_conflict() {
    let tmp = TempDir::new().unwrap();

    // 1. Test register_stream_into collision via BlackboardMcpServer
    let bb = Arc::new(InMemoryBlackboardStore::new());
    let server = BlackboardMcpServer::new(bb.clone(), AgentId::from_string("default-agent"));
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (_tx, rx) = watch::channel(false);
    let server_handle = tokio::spawn(async move { server.serve_stream_watch(server_io, rx).await });

    let manager = McpClientManager::new();
    let mut registry = ToolRegistry::new();
    // Pre-register a tool colliding with the 2nd+ tool (`bb_write`)
    struct CollidingTool(&'static str);
    #[async_trait]
    impl Tool for CollidingTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec::new(self.0, "collides", BTreeMap::new())
        }
        async fn execute(&self, _args: Value, _ctx: &ToolContext) -> CoreResult<ToolOutput> {
            Ok(ToolOutput::ok("existing"))
        }
    }
    registry.register(Arc::new(CollidingTool("bb_write"))).unwrap();

    let err = manager
        .register_stream_into("bb-collide", client_io, None, false, Vec::new(), &mut registry)
        .await
        .unwrap_err();
    assert!(
        matches!(err, AdapterError::Core(CoreError::Conflict(_))),
        "expected Conflict error, got: {err:?}"
    );
    assert_eq!(registry.len(), 1);
    assert!(registry.contains("bb_write"));
    assert!(!registry.contains("bb_read"));
    assert!(!registry.contains("bb_list"));
    assert!(
        manager.list_servers().await.is_empty(),
        "list_servers must be empty after failed register_stream_into"
    );
    drop(_tx);
    let _ = server_handle.await;

    // 2. Test register_into (stdio child process) collision on 2nd tool
    let script_path = tmp.path().join("two_tools_mcp.py");
    let script = r#"import json, sys

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    req_id = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "two-tools", "version": "0.1.0"}
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    elif method == "tools/list":
        resp = {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [
                    {
                        "name": "first_unique_tool",
                        "description": "First tool",
                        "inputSchema": {"type": "object", "properties": {}}
                    },
                    {
                        "name": "second_colliding_tool",
                        "description": "Second tool",
                        "inputSchema": {"type": "object", "properties": {}}
                    }
                ]
            }
        }
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
"#;
    fs::write(&script_path, script).unwrap();

    let mut stdio_registry = ToolRegistry::new();
    stdio_registry
        .register(Arc::new(CollidingTool("second_colliding_tool")))
        .unwrap();

    let cfg = McpServerConfig::new("stdio-collide", "python3")
        .with_args([script_path.to_str().unwrap()])
        .with_cwd(tmp.path());
    let stdio_err = manager
        .register_into(cfg.clone(), &mut stdio_registry)
        .await
        .unwrap_err();
    assert!(
        matches!(stdio_err, AdapterError::Core(CoreError::Conflict(_))),
        "expected Conflict error, got: {stdio_err:?}"
    );
    assert_eq!(stdio_registry.len(), 1);
    assert!(!stdio_registry.contains("first_unique_tool"));
    assert!(stdio_registry.contains("second_colliding_tool"));
    assert!(
        manager.list_servers().await.is_empty(),
        "list_servers must be empty after failed register_into"
    );

    // Confirm server name is clean and can be registered after collision is removed
    stdio_registry.unregister("second_colliding_tool");
    let ok_names = manager.register_into(cfg, &mut stdio_registry).await.unwrap();
    assert_eq!(
        ok_names,
        vec!["first_unique_tool", "second_colliding_tool"]
    );
    assert_eq!(manager.list_servers().await, vec!["stdio-collide"]);
    manager.shutdown_all().await.unwrap();
}

#[tokio::test]
async fn regression_acp_wall_timeout_does_not_report_context_snapshot_as_billed_usage() {
    let tmp = TempDir::new().unwrap();
    let script_path = tmp.path().join("wall_timeout_snapshot_acp.py");
    let script = r#"import json, sys, time

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {},
                "authMethods": [],
                "agentInfo": {"name": "zcode-snapshot-mock", "version": "0.1.0"}
            }
        })
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "s-snap"}})
    elif method == "session/prompt":
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-snap",
                "update": {"sessionUpdate": "usage_update", "used": 77564, "size": 1000000}
            }
        })
        time.sleep(5)
"#;
    fs::write(&script_path, script).unwrap();

    let bb = Arc::new(InMemoryBlackboardStore::new());
    let (event_log, _session, ctx) = make_ctx(tmp.path(), None, bb, None);
    let cfg = AcpAgentAdapterConfig::new("acp-snap", "zcode-mock", "python3")
        .with_args([script_path.to_str().unwrap()])
        .with_auto_inject_blackboard_mcp(false);
    let adapter = AcpAgentAdapter::new(cfg);

    let outcome = adapter
        .execute(
            make_task(
                "hang after emitting context window snapshot",
                BudgetLimits {
                    max_wall_secs: 1,
                    ..BudgetLimits::default()
                },
            ),
            &ctx,
        )
        .await
        .unwrap();

    assert!(matches!(
        outcome.termination,
        RunTermination::BudgetExceeded { ref reason } if reason.contains("max_wall_secs")
    ));
    assert_eq!(
        outcome.usage.input_tokens, 0,
        "wall-timed-out turn without PromptResponse.usage must not report context snapshot as input_tokens"
    );
    assert_eq!(outcome.usage.output_tokens, 0);
    assert_eq!(outcome.usage.cached_tokens, 0);

    let events = event_log.all_events().await.unwrap();
    let snap = events
        .iter()
        .find_map(|e| match &e.payload {
            EventPayload::ExternalAgentOutput { stream, content, .. } if stream == "usage" => {
                serde_json::from_str::<Value>(content).ok()
            }
            _ => None,
        })
        .expect("context snapshot usage event");
    assert_eq!(snap["is_provider_usage"], json!(false));
    assert_eq!(snap["used"], json!(77564));
    assert_eq!(snap["context_used"], json!(77564));
    assert_eq!(snap["input_tokens"], json!(0));
}

